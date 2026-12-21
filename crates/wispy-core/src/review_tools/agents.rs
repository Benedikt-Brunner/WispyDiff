//! Agent IDs are conversation IDs within the current stack.

use serde_json::{json, Value};

use super::{string, ReviewTools, Tool};
use crate::assistant::{AgentMessage, Thread};

pub(super) fn tools() -> [Tool; 3] {
    [
        Tool {
            name: "list_agents",
            description: "List agent IDs, roles, scopes and status for this range, including yourself. Set stack=true to include other ranges in this stack.",
            input_schema: json!({"type":"object", "properties":{"stack":{"type":"boolean"}}}),
        },
        Tool {
            name: "read_conversation",
            description: "Read recent messages and their IDs by agent_id from list_agents. Omit agent_id for your own conversation, including the current question.",
            input_schema: json!({"type":"object", "properties":{"agent_id":{"type":"string"}}}),
        },
        Tool {
            name: "send_message",
            description: "Queue an actionable update for another conversation's next turn. For user_request, supply the reviewer's original_message_id from your own read_conversation. Do not broadcast or send acknowledgements.",
            input_schema: json!({"type":"object", "properties":{
                "agent_id":{"type":"string"}, "text":{"type":"string"},
                "intent":{"type":"string", "enum":["information", "suggestion", "user_request"]},
                "original_message_id":{"type":"string"}
            }, "required":["agent_id", "text", "intent"]}),
        },
    ]
}

impl ReviewTools<'_> {
    pub(super) fn agent_tool(&self, name: &str, args: &Value) -> Result<String, String> {
        let threads = self.service.agent_threads(self.snapshot).map_err(|e| e.to_string())?;
        if name == "list_agents" {
            let (lo, hi) = self.range;
            let prs: Vec<_> = self.snapshot.stack.prs[lo..=hi].iter().map(|p| p.number).collect();
            let mut agents = Vec::new();
            for (thread, busy) in &threads {
                let current = thread.id == self.caller.id;
                if args["stack"] != true && !current && thread.prs != prs { continue; }
                let status = if *busy { "busy" } else if thread.messages.last().is_some_and(|m| m.error) { "error" } else { "idle" };
                agents.push(json!({"agent_id":thread.id, "current":current, "prs":thread.prs, "role":"assistant", "status":status}));
            }
            return Ok(Value::Array(agents).to_string());
        }
        let id = if name == "read_conversation" && args.get("agent_id").is_none() { self.caller.id.clone() } else { string(args, "agent_id")? };
        let (thread, _) = threads.iter().find(|(t, _)| t.id == id).ok_or("unknown agent in this stack")?;
        if name == "read_conversation" {
            return Ok(transcript(thread));
        }
        if id == self.caller.id {
            return Err("address another agent".into());
        }
        let text = string(args, "text")?;
        if text.trim().is_empty() || text.len() > 16_384 {
            return Err("provide nonempty text up to 16 KiB".into());
        }
        let intent = string(args, "intent")?;
        let mut message = AgentMessage { seq: 0, sender: self.caller.id.clone(), recipient: id, text, intent, original_message_id: None, original_text: None };
        match message.intent.as_str() {
            "information" | "suggestion" => {}
            "user_request" => {
                let original = string(args, "original_message_id")?;
                let (_, m) = self.caller.messages.iter().enumerate()
                    .find(|(i, m)| m.role == "user" && message_id(self.caller, *i) == original)
                    .ok_or("expected a reviewer message ID from your own conversation")?;
                message.original_message_id = Some(original);
                message.original_text = Some(m.text.clone());
            }
            _ => return Err("expected information, suggestion or user_request".into()),
        }
        self.service.send_agent_message(&message).map_err(|e| e.to_string())?;
        Ok(json!({"status":"queued", "agent_id":message.recipient}).to_string())
    }
}

// Thread messages are append-only. Qualify the ordinal so IDs cannot cross conversations.
fn message_id(thread: &Thread, index: usize) -> String {
    format!("{}:{}", thread.id, index + 1)
}

fn transcript(thread: &Thread) -> String {
    let mut messages = Vec::new();
    let mut remaining = 64 * 1024 - 64; // Leave room for the JSON envelope.
    let mut truncated = false;
    for (i, m) in thread.messages.iter().enumerate().rev().take(40) {
        let mut text = m.text.as_str();
        if text.len() > 8192 {
            text = &text[..text.floor_char_boundary(8192)];
            truncated = true;
        }
        let entry = json!({"message_id":message_id(thread, i), "role":m.role, "text":text, "error":m.error});
        let bytes = entry.to_string().len() + 1;
        if bytes > remaining { break; }
        remaining -= bytes;
        messages.push(entry);
    }
    truncated |= messages.len() != thread.messages.len();
    messages.reverse();
    json!({"messages":messages, "truncated":truncated}).to_string()
}
