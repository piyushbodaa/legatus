use crate::error::Result;
use crate::events::EventBus;
use crate::models::{AgentMessage, BlackboardEntry, SwarmEvent, SwarmEventKind};
use crate::store::Store;
use chrono::Utc;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

struct CachedMissionContext {
    bb_gen: u64,
    max_chars: usize,
    bb_section: String,
    broadcast_messages: Vec<AgentMessage>,
}

/// Shared mission-scoped Blackboard and Agent-to-Agent message board.
#[derive(Clone)]
pub struct Blackboard {
    store: Store,
    events: EventBus,
    cache: Arc<Mutex<HashMap<String, CachedMissionContext>>>,
}

impl Blackboard {
    pub fn new(store: Store, events: EventBus) -> Self {
        Self {
            store,
            events,
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn set(
        &self,
        mission_id: &str,
        key: impl Into<String>,
        value: Value,
        author: impl Into<String>,
    ) -> Result<BlackboardEntry> {
        let key = key.into();
        let author = author.into();
        let entry = self.store.upsert_blackboard(mission_id, &key, &value, &author)?;
        self.events.emit(
            SwarmEvent::new(
                mission_id,
                SwarmEventKind::BlackboardUpdated,
                format!("Blackboard key '{}' updated (v{}) by {}", entry.key, entry.version, entry.author),
            )
            .with_agent(&entry.author)
            .with_data(json!({
                "key": entry.key,
                "version": entry.version,
                "author": entry.author,
            })),
        );
        Ok(entry)
    }

    pub fn list(&self, mission_id: &str) -> Result<Vec<BlackboardEntry>> {
        self.store.list_blackboard(mission_id)
    }

    pub fn post_message(
        &self,
        mission_id: &str,
        sender: impl Into<String>,
        recipient: impl Into<String>,
        topic: impl Into<String>,
        content: impl Into<String>,
    ) -> Result<AgentMessage> {
        let msg = AgentMessage {
            id: Uuid::new_v4().to_string(),
            mission_id: mission_id.to_string(),
            sender: sender.into(),
            recipient: recipient.into(),
            topic: topic.into(),
            content: content.into(),
            created_at: Utc::now(),
        };
        self.store.insert_message(&msg)?;
        self.events.emit(
            SwarmEvent::new(
                mission_id,
                SwarmEventKind::AgentMessage,
                format!(
                    "[{} -> {}] ({}) {}",
                    msg.sender,
                    msg.recipient,
                    msg.topic,
                    truncate(&msg.content, 160)
                ),
            )
            .with_agent(&msg.sender)
            .with_data(json!({
                "message_id": msg.id,
                "sender": msg.sender,
                "recipient": msg.recipient,
                "topic": msg.topic,
            })),
        );
        Ok(msg)
    }

    pub fn messages_for(&self, mission_id: &str, agent_name: &str) -> Result<Vec<AgentMessage>> {
        let all = self.store.list_messages(mission_id)?;
        Ok(all
            .into_iter()
            .filter(|m| m.recipient == "*" || m.recipient.eq_ignore_ascii_case(agent_name))
            .collect())
    }

    /// Build a compact prompt context block containing current shared blackboard facts and peer messages.
    pub fn render_context(
        &self,
        mission_id: &str,
        agent_name: &str,
        max_chars: usize,
    ) -> Result<String> {
        let bb_gen = self.store.blackboard_gen();
        let can_share = !self.store.has_directed_messages();
        // Fast path: when all messages are broadcasts (`*`) and nothing changed since the last
        // render, reuse the cached mission-level snapshot without hitting SQLite.
        if can_share
            && let Some(cached) = self.cache.lock().get(mission_id)
            && cached.bb_gen == bb_gen
            && cached.max_chars == max_chars
        {
            return Ok(format_context(
                &cached.bb_section,
                &cached.broadcast_messages,
                max_chars,
            ));
        }

        let (entries, messages) = self.store.list_blackboard_context(mission_id, agent_name)?;
        let bb_section = format_blackboard_entries(&entries, max_chars);
        let has_directed = messages.iter().any(|m| m.recipient != "*");
        if can_share && !has_directed {
            let mut cache = self.cache.lock();
            if cache.len() > 64 {
                cache.clear();
            }
            cache.insert(
                mission_id.to_string(),
                CachedMissionContext {
                    bb_gen,
                    max_chars,
                    bb_section: bb_section.clone(),
                    broadcast_messages: messages.clone(),
                },
            );
        }
        Ok(format_context(&bb_section, &messages, max_chars))
    }

    /// Parse inline `[[BLACKBOARD ...]]` and `[[MESSAGE ...]]` directives without touching SQLite yet.
    pub fn parse_directives(
        mission_id: &str,
        author: &str,
        text: &str,
    ) -> (Vec<(String, Value, String)>, Vec<AgentMessage>) {
        if !text.contains("[[") {
            return (Vec::new(), Vec::new());
        }
        let mut bb = Vec::new();
        let mut msgs = Vec::new();

        // Parse [[BLACKBOARD key="..."]]...[[/BLACKBOARD]]
        let mut cursor = text;
        while let Some(start) = cursor.find("[[BLACKBOARD ") {
            let after_start = &cursor[start + "[[BLACKBOARD ".len()..];
            let Some(header_end) = after_start.find("]]") else {
                break;
            };
            let header = &after_start[..header_end];
            let body_start = &after_start[header_end + 2..];
            let Some(close_idx) = body_start.find("[[/BLACKBOARD]]") else {
                break;
            };
            let body = body_start[..close_idx].trim();
            if let Some(key) = parse_attr(header, "key") {
                let parsed_val = serde_json::from_str::<Value>(body)
                    .unwrap_or_else(|_| Value::String(body.to_string()));
                bb.push((key, parsed_val, author.to_string()));
            }
            cursor = &body_start[close_idx + "[[/BLACKBOARD]]".len()..];
        }

        // Parse [[MESSAGE to="..." topic="..."]]...[[/MESSAGE]]
        let mut cursor = text;
        while let Some(start) = cursor.find("[[MESSAGE ") {
            let after_start = &cursor[start + "[[MESSAGE ".len()..];
            let Some(header_end) = after_start.find("]]") else {
                break;
            };
            let header = &after_start[..header_end];
            let body_start = &after_start[header_end + 2..];
            let Some(close_idx) = body_start.find("[[/MESSAGE]]") else {
                break;
            };
            let body = body_start[..close_idx].trim();
            let to = parse_attr(header, "to").unwrap_or_else(|| "*".to_string());
            let topic = parse_attr(header, "topic").unwrap_or_else(|| "update".to_string());
            if !body.is_empty() {
                msgs.push(AgentMessage {
                    id: Uuid::new_v4().to_string(),
                    mission_id: mission_id.to_string(),
                    sender: author.to_string(),
                    recipient: to,
                    topic,
                    content: body.to_string(),
                    created_at: Utc::now(),
                });
            }
            cursor = &body_start[close_idx + "[[/MESSAGE]]".len()..];
        }

        (bb, msgs)
    }

    pub fn build_blackboard_event(mission_id: &str, entry: &BlackboardEntry) -> SwarmEvent {
        SwarmEvent::new(
            mission_id,
            SwarmEventKind::BlackboardUpdated,
            format!(
                "Blackboard key '{}' updated (v{}) by {}",
                entry.key, entry.version, entry.author
            ),
        )
        .with_agent(&entry.author)
        .with_data(json!({
            "key": entry.key,
            "version": entry.version,
            "author": entry.author,
        }))
    }

    pub fn build_message_event(mission_id: &str, msg: &AgentMessage) -> SwarmEvent {
        SwarmEvent::new(
            mission_id,
            SwarmEventKind::AgentMessage,
            format!(
                "[{} -> {}] ({}) {}",
                msg.sender,
                msg.recipient,
                msg.topic,
                truncate(&msg.content, 160)
            ),
        )
        .with_agent(&msg.sender)
        .with_data(json!({
            "message_id": msg.id,
            "sender": msg.sender,
            "recipient": msg.recipient,
            "topic": msg.topic,
        }))
    }

    /// Parse lightweight inline directives emitted by any model or CLI agent:
    ///   [[BLACKBOARD key="some_key"]]value...[[/BLACKBOARD]]
    ///   [[MESSAGE to="*" topic="finding"]]message...[[/MESSAGE]]
    /// Returns the number of applied directives.
    pub fn extract_and_apply_directives(
        &self,
        mission_id: &str,
        author: &str,
        text: &str,
    ) -> usize {
        if !text.contains("[[") {
            return 0;
        }
        let (bb, msgs) = Self::parse_directives(mission_id, author, text);
        let mut count = 0;
        for (key, val, auth) in bb {
            if self.set(mission_id, key, val, auth).is_ok() {
                count += 1;
            }
        }
        for msg in msgs {
            if self.store.insert_message(&msg).is_ok() {
                self.events.emit(Self::build_message_event(mission_id, &msg));
                count += 1;
            }
        }
        count
    }
}

fn parse_attr(header: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let mut offset = 0;
    while let Some(rel) = header[offset..].find(&needle) {
        let pos = offset + rel;
        let boundary = pos == 0 || header[..pos].ends_with(|c: char| c.is_ascii_whitespace());
        let value_start = pos + needle.len();
        if boundary {
            let rest = &header[value_start..];
            let end = rest.find('"')?;
            return Some(rest[..end].to_string());
        }
        offset = value_start;
    }
    None
}

fn format_blackboard_entries(entries: &[BlackboardEntry], max_chars: usize) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut buf = String::from("## Shared Legion Blackboard\n");
    for entry in entries {
        let val_str = match &entry.value {
            Value::String(s) => std::borrow::Cow::Borrowed(s.as_str()),
            other => std::borrow::Cow::Owned(serde_json::to_string(other).unwrap_or_default()),
        };
        let entry_cap = if entry.key == "earlier_report" {
            max_chars.min(6_000)
        } else {
            800
        };
        buf.push_str(&format!(
            "- **{}** (v{}, by {}): {}\n",
            entry.key,
            entry.version,
            entry.author,
            truncate(&val_str, entry_cap)
        ));
    }
    buf.push('\n');
    buf
}

fn format_context(bb_section: &str, messages: &[AgentMessage], max_chars: usize) -> String {
    if bb_section.is_empty() && messages.is_empty() {
        return String::new();
    }
    let mut buf = String::with_capacity(bb_section.len() + messages.len() * 96);
    buf.push_str(bb_section);
    if !messages.is_empty() {
        buf.push_str("## Peer Swarm Messages\n");
        for msg in messages.iter().rev().take(12).rev() {
            buf.push_str(&format!(
                "- [{} -> {} | {}]: {}\n",
                msg.sender,
                msg.recipient,
                msg.topic,
                truncate(&msg.content, 500)
            ));
        }
        buf.push('\n');
    }
    if buf.len() > max_chars {
        let mut end = max_chars;
        while end > 0 && !buf.is_char_boundary(end) {
            end -= 1;
        }
        buf.truncate(end);
        buf.push_str("\n...[blackboard truncated]\n");
    }
    buf
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Mission, MissionStatus, Topology, UsageStats};
    use serde_json::json;

    #[test]
    fn render_context_cache_invalidates_and_isolates_directed_messages() {
        let store = Store::open(":memory:").unwrap();
        let now = Utc::now();
        store
            .insert_mission(&Mission {
                id: "m1".into(),
                title: "T".into(),
                objective: "O".into(),
                topology: Topology::Legion,
                status: MissionStatus::Running,
                working_dir: None,
                commander_route: "a".into(),
                worker_route: "a".into(),
                critic_route: None,
                max_concurrency: 1,
                enable_critic: false,
                max_revisions: 0,
                final_output: None,
                error: None,
                usage: UsageStats::default(),
                config_json: json!({}),
                created_at: now,
                started_at: Some(now),
                completed_at: None,
            })
            .unwrap();
        let events = EventBus::new(store.clone());
        let bb = Blackboard::new(store, events);

        bb.set("m1", "fact", json!("v1"), "worker_a").unwrap();
        bb.post_message("m1", "worker_a", "*", "status", "broadcast one")
            .unwrap();

        let ctx_b = bb.render_context("m1", "worker_b", 8000).unwrap();
        let ctx_c = bb.render_context("m1", "worker_c", 8000).unwrap();
        assert_eq!(ctx_b, ctx_c);
        assert!(ctx_b.contains("v1"));
        assert!(ctx_b.contains("broadcast one"));

        // Mutating the blackboard invalidates the cache immediately.
        bb.set("m1", "fact", json!("v2"), "worker_b").unwrap();
        let updated = bb.render_context("m1", "worker_c", 8000).unwrap();
        assert!(updated.contains("v2"));

        // Directed messages must never leak across recipients.
        bb.post_message("m1", "worker_a", "worker_b", "secret", "only for b")
            .unwrap();
        let b_after = bb.render_context("m1", "worker_b", 8000).unwrap();
        let c_after = bb.render_context("m1", "worker_c", 8000).unwrap();
        assert!(b_after.contains("only for b"));
        assert!(!c_after.contains("only for b"));
    }
}
