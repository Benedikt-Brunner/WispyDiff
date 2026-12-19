//! Agent IDs are conversation IDs. A planned block has an address but no thread until opened.

use serde_json::{json, Value};

use super::{string, ReviewTools, Tool};
use crate::assistant::{AgentMessage, Finding, Thread, WalkthroughRole};

pub(super) fn finding_tools() -> [Tool; 2] {
    [
        Tool {
            name: "list_findings",
            description: "Read this walkthrough's evidence in chronological order. The last entry per ID is the current assessment.",
            input_schema: json!({"type":"object", "properties":{}}),
        },
        Tool {
            name: "update_finding",
            description: "Record a finding with a title, or append evidence to an existing ID. Optionally link a draft ref or proposal ID. Withdrawing a finding leaves comments unchanged.",
            input_schema: json!({"type":"object", "properties":{
                "id":{"type":"string"}, "title":{"type":"string"}, "draft":{"type":"string"},
                "evidence":{"type":"string"}, "status":{"enum":["open","withdrawn"]}
            }, "required":["status","evidence"]}),
        },
    ]
}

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
            description: "Queue a message for another agent. Started walkthrough agents can wake automatically. Send only actionable updates, never acknowledgements. For user_request, supply the reviewer's original_message_id from your own read_conversation. Do not broadcast to regular chats.",
            input_schema: json!({"type":"object", "properties":{
                "agent_id":{"type":"string"}, "text":{"type":"string"},
                "intent":{"type":"string", "enum":["information", "suggestion", "user_request"]},
                "original_message_id":{"type":"string"}
            }, "required":["agent_id", "text", "intent"]}),
        },
    ]
}

impl ReviewTools<'_> {
    pub(super) fn finding_tool(&self, name: &str, args: &Value) -> Result<String, String> {
        let threads = self.service.agent_threads(self.snapshot).map_err(|e| e.to_string())?;
        let mut history: Vec<_> = threads.iter().filter(|(t, _)| t.walkthrough.is_some()
            && t.prs == self.caller.prs && t.walkthrough_head == self.caller.walkthrough_head)
            .flat_map(|(t, _)| t.findings.iter().map(move |f| (&t.id, f))).collect();
        history.sort_by_key(|(_, f)| f.at);
        let drafts = self.service.shown_drafts(self.snapshot).map_err(|e| e.to_string())?;
        if name == "list_findings" {
            let entries: Vec<_> = history.iter().map(|(agent, f)| {
                let status = f.draft.as_ref().map(|id| drafts.iter().find(|d| d.draft.id == *id)
                    .map_or(json!("no longer pending"), |d| json!(d.draft.status)));
                json!({"agent_id":agent, "finding":f, "comment_status":status})
            }).collect();
            return Ok(Value::Array(entries).to_string());
        }
        let status = string(args, "status")?;
        let evidence = string(args, "evidence")?;
        if !matches!(status.as_str(), "open" | "withdrawn") || evidence.trim().is_empty() || evidence.len() > 16384 {
            return Err("provide evidence up to 16 KiB and status open or withdrawn".into());
        }
        let (id, title, mut draft) = if args.get("id").is_some() {
            let id = string(args, "id")?;
            let (_, last) = history.iter().rev().find(|(_, f)| f.id == id).ok_or("unknown finding")?;
            (id, last.title.clone(), last.draft.clone())
        } else {
            let title = string(args, "title")?;
            if title.trim().is_empty() || title.len() > 512 || status != "open" { return Err("start with an open finding and a short title".into()); }
            (crate::drafts::new_id(), title, None)
        };
        if args.get("draft").is_some() {
            let link = string(args, "draft")?;
            let state = self.lock();
            let target = state.0.iter().find(|r| r.name == link).map_or(&link, |r| &r.draft);
            if !drafts.iter().any(|d| d.draft.id == *target) { return Err("unknown draft or proposal".into()); }
            draft = Some(target.clone());
        }
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as i64;
        let finding = Finding { id, title, evidence, status, draft, at };
        let reply = json!(finding).to_string();
        self.service.record_finding(&self.caller.id, finding).map_err(|e| e.to_string())?;
        Ok(reply)
    }

    pub(super) fn agent_tool(&self, name: &str, args: &Value) -> Result<String, String> {
        let threads = self.service.agent_threads(self.snapshot).map_err(|e| e.to_string())?;
        let mut agents = Vec::new();
        let stack = name != "list_agents" || args["stack"] == true;
        let (lo, hi) = self.range;
        let prs: Vec<_> = self.snapshot.stack.prs[lo..=hi].iter().map(|p| p.number).collect();
        for (thread, busy) in &threads {
            let current = thread.id == self.caller.id;
            if !stack && !current && (thread.prs != prs || thread.walkthrough_head.as_ref().is_some_and(|h| h != &self.snapshot.heads[hi])) {
                continue;
            }
            let (role, block) = match &thread.walkthrough {
                None => ("assistant", None),
                Some(WalkthroughRole::Planner) => ("planner", None),
                Some(WalkthroughRole::Block { plan, index }) => ("block", plan.blocks.get(*index)),
            };
            let status = if *busy { "busy" } else if thread.messages.last().is_some_and(|m| m.error) { "error" } else { "idle" };
            agents.push(json!({"agent_id":thread.id, "current":current, "prs":thread.prs, "role":role, "block":block, "status":status}));
            if let Some(plan) = &thread.plan {
                for (index, block) in plan.blocks.iter().enumerate() {
                    let id = thread.block_id(index);
                    // Older started blocks have random IDs. Keep those addresses too.
                    if threads.iter().any(|(t, _)| t.id == id || (t.prs == thread.prs && t.walkthrough_head == thread.walkthrough_head &&
                        matches!(&t.walkthrough, Some(WalkthroughRole::Block {plan: p, index: i}) if p == plan && *i == index))) {
                        continue;
                    }
                    agents.push(json!({"agent_id":id, "current":false, "prs":thread.prs, "role":"block", "block":block, "status":"unstarted"}));
                }
            }
        }
        if name == "list_agents" {
            return Ok(Value::Array(agents).to_string());
        }
        let id = if name == "read_conversation" && args.get("agent_id").is_none() { self.caller.id.clone() } else { string(args, "agent_id")? };
        if !agents.iter().any(|a| a["agent_id"] == id) {
            return Err("unknown agent in this stack".into());
        }
        if name == "read_conversation" {
            let thread = threads.iter().find(|(t, _)| t.id == id).map(|(t, _)| t);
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
        let mut message = AgentMessage { seq: 0, chains: self.chains.clone(), sender: self.caller.id.clone(), recipient: id, text, intent, original_message_id: None, original_text: None };
        match message.intent.as_str() {
            "information" | "suggestion" => {}
            "user_request" => {
                let original = string(args, "original_message_id")?;
                let (_, m) = self.caller.messages.iter().enumerate()
                    .find(|(i, _)| role(self.caller, *i) == "user" && message_id(self.caller, *i) == original)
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

// The UI starts each walkthrough role with a generated question, not a reviewer instruction.
fn role(thread: &Thread, index: usize) -> &str {
    if thread.walkthrough.is_some() && index == 0 { "system" } else { &thread.messages[index].role }
}

// Thread messages are append-only. Qualify the ordinal so IDs cannot cross conversations.
fn message_id(thread: &Thread, index: usize) -> String {
    format!("{}:{}", thread.id, index + 1)
}

fn transcript(thread: Option<&Thread>) -> String {
    let mut messages = Vec::new();
    let mut remaining = 64 * 1024 - 64; // Leave room for the JSON envelope.
    let mut truncated = false;
    if let Some(t) = thread {
        for (i, m) in t.messages.iter().enumerate().rev().take(40) {
            let mut text = m.text.as_str();
            if text.len() > 8192 {
                text = &text[..text.floor_char_boundary(8192)];
                truncated = true;
            }
            let entry = json!({"message_id":message_id(t, i), "role":role(t, i), "text":text, "error":m.error});
            let bytes = entry.to_string().len() + 1;
            if bytes > remaining { break; }
            remaining -= bytes;
            messages.push(entry);
        }
        truncated |= messages.len() != t.messages.len();
    }
    messages.reverse();
    json!({"messages":messages, "truncated":truncated}).to_string()
}
