//! Desktop OS notifications for inbound messages, files and calls while the
//! main window is hidden or unfocused.

use std::sync::atomic::Ordering;

use tauri::{AppHandle, Manager, UserAttentionType};
use tauri_plugin_notification::NotificationExt;

use crate::messages::{DmMessage, Event};
use crate::state::AppState;

const BODY_MAX_CHARS: usize = 100;

enum Kind<'a> {
    Call,
    Text(&'a str),
    Voice,
    File(&'a str),
    Group { room_id: &'a str, content: &'a str },
}

pub fn on_event(app: &AppHandle, event: &Event) {
    let (peer_id, kind) = match event {
        Event::CallInviteReceived { peer_id, .. } => (peer_id, Kind::Call),
        // Skip OS notifications for unknown-peer message requests to prevent spam floods.
        Event::DmReceived {
            is_request: true, ..
        } => return,
        Event::DmReceived {
            peer_id,
            message: DmMessage::Text { content, .. },
            ..
        } => (peer_id, Kind::Text(content)),
        Event::DmReceived {
            peer_id,
            message: DmMessage::VoiceNote { .. },
            ..
        } => (peer_id, Kind::Voice),
        Event::DmFileOffered {
            peer_id, message, ..
        } => (
            peer_id,
            Kind::File(message.file_name.as_deref().unwrap_or("file")),
        ),
        Event::GroupMessageReceived { room_id, message } => (
            &message.sender_id,
            Kind::Group {
                room_id,
                content: &message.content,
            },
        ),
        _ => return,
    };
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    if !state.notifications_enabled.load(Ordering::Acquire) {
        return;
    }
    let window = app.get_webview_window("main");
    let visible = window
        .as_ref()
        .is_some_and(|w| w.is_visible().unwrap_or(false));
    if visible
        && window
            .as_ref()
            .is_some_and(|w| w.is_focused().unwrap_or(false))
    {
        return;
    }
    let name = match state.storage.get_contact(peer_id) {
        Ok(Some(contact)) if contact.blocked => return,
        Ok(Some(contact)) if !contact.display_name.trim().is_empty() => contact.display_name,
        Ok(_) => short_id(peer_id),
        Err(e) => {
            tracing::debug!("notification contact lookup failed: {e}");
            short_id(peer_id)
        }
    };
    let (title, body) = match kind {
        Kind::Call => {
            if visible {
                if let Some(w) = &window {
                    let _ = w.request_user_attention(Some(UserAttentionType::Critical));
                }
            }
            (
                "Incoming call".to_string(),
                format!("{name} is calling on Nafaq"),
            )
        }
        Kind::Text(content) => (name, preview(content)),
        Kind::Voice => (name, "Sent a voice message".to_string()),
        Kind::File(file_name) => (name, format!("Sent a file: {file_name}")),
        Kind::Group { room_id, content } => {
            let room_name = state
                .storage
                .get_group_room(room_id)
                .ok()
                .flatten()
                .map(|r| r.name)
                .unwrap_or_else(|| "Group".to_string());
            (room_name, format!("{name}: {}", preview(content)))
        }
    };
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        tracing::debug!("notification failed: {e}");
    }
}

fn short_id(peer_id: &str) -> String {
    match peer_id.char_indices().nth(8) {
        Some((i, _)) => format!("{}…", &peer_id[..i]),
        None => peer_id.to_string(),
    }
}

fn preview(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return "New message".into();
    }
    match text.char_indices().nth(BODY_MAX_CHARS) {
        Some((i, _)) => format!("{}…", text[..i].trim_end()),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_truncates_on_char_boundary_and_hides_empty() {
        assert_eq!(preview("  hi  "), "hi");
        assert_eq!(preview("   "), "New message");
        let long = "سلام ".repeat(40);
        let out = preview(&long);
        assert!(out.ends_with('…'));
        assert!(out.chars().count() <= BODY_MAX_CHARS + 1);
    }

    #[test]
    fn short_id_keeps_eight_chars() {
        assert_eq!(short_id("abcdef0123456789"), "abcdef01…");
        assert_eq!(short_id("abc"), "abc");
    }
}
