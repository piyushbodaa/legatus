use crate::error::Result;
use crate::events::EventBus;
use crate::models::{AgentMessage, BlackboardEntry, SwarmEvent, SwarmEventKind};
use crate::store::Store;
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

/// Shared mission-scoped Blackboard and Agent-to-Agent message board.
#[derive(Clone)]
pub struct Blackboard {
    store: Store,
    events: EventBus,
}

impl Blackboard {
    pub fn new(store: Store, events: EventBus) -> Self {
        Self { store, events }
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
        let entries = self.list(mission_id)?;
        let messages = self.messages_for(mission_id, agent_name)?;

        if entries.is_empty() && messages.is_empty() {
            return Ok(String::new());
        }

        let mut buf = String::new();
        if !entries.is_empty() {
            buf.push_str("## Shared Legion Blackboard\n");
            for entry in entries {
                let val_str = match &entry.value {
                    Value::String(s) => s.clone(),
                    other => serde_json::to_string(other).unwrap_or_default(),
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
        }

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
        Ok(buf)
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
        let mut count = 0;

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
                if self.set(mission_id, key, parsed_val, author).is_ok() {
                    count += 1;
                }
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
            if !body.is_empty()
                && self
                    .post_message(mission_id, author, to, topic, body)
                    .is_ok()
            {
                count += 1;
            }
            cursor = &body_start[close_idx + "[[/MESSAGE]]".len()..];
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

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}
