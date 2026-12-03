use std::collections::BTreeMap;

use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ActivityStatus {
    Running,
    Completed,
    Failed,
    Declined,
    Interrupted,
}

pub struct Activity {
    pub title: &'static str,
    pub detail: Option<String>,
    pub summary: BTreeMap<u64, String>,
    pub status: ActivityStatus,
}

pub enum Change {
    Item { id: String, activity: Activity },
    Summary { id: String, index: u64, text: String },
}

impl Activity {
    pub const fn thinking(status: ActivityStatus) -> Self {
        Self { title: "Thinking", detail: None, summary: BTreeMap::new(), status }
    }

    pub(super) fn from_item(item: &Value, started: bool) -> Option<Self> {
        let (title, detail) = match item["type"].as_str()? {
            "reasoning" => ("Thinking", None),
            "commandExecution" => ("Command", string(item, "command")),
            "fileChange" => ("File changes", file_paths(item)),
            "mcpToolCall" => ("MCP tool", tool_name(item, "server")),
            "dynamicToolCall" => ("Tool", tool_name(item, "namespace")),
            "collabAgentToolCall" => ("Agent tool", string(item, "tool")),
            "subAgentActivity" => ("Agent activity", string(item, "agentPath")),
            "webSearch" => ("Web search", string(item, "query")),
            "imageView" => ("Viewed image", string(item, "path")),
            "imageGeneration" => ("Image generation", string(item, "savedPath")),
            "plan" => ("Plan", string(item, "text")),
            "contextCompaction" => ("Context compaction", None),
            "enteredReviewMode" | "exitedReviewMode" => ("Review", string(item, "review")),
            "sleep" => ("Wait", None),
            _ => return None,
        };
        let status = match item["status"].as_str() {
            Some("failed") => ActivityStatus::Failed,
            Some("declined") => ActivityStatus::Declined,
            Some("interrupted") => ActivityStatus::Interrupted,
            Some("completed" | "succeeded") => ActivityStatus::Completed,
            _ if started => ActivityStatus::Running,
            _ if item["success"] == false => ActivityStatus::Failed,
            _ => ActivityStatus::Completed,
        };
        let summary = item["summary"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(index, line)| {
                Some((u64::try_from(index).ok()?, line.as_str()?.to_owned()))
            })
            .collect();
        Some(Self { title, detail, summary, status })
    }
}

impl Change {
    pub(super) fn from_event(method: &str, params: &Value) -> Option<Self> {
        match method {
            "item/started" | "item/completed" => {
                let item = &params["item"];
                Some(Self::Item {
                    id: item["id"].as_str()?.into(),
                    activity: Activity::from_item(item, method == "item/started")?,
                })
            }
            "item/reasoning/summaryTextDelta" => Some(Self::Summary {
                id: params["itemId"].as_str()?.into(),
                index: params["summaryIndex"].as_u64()?,
                text: params["delta"].as_str().filter(|delta| !delta.is_empty())?.into(),
            }),
            _ => None,
        }
    }
}

fn string(item: &Value, field: &str) -> Option<String> {
    item[field].as_str().filter(|text| !text.is_empty()).map(|text| {
        let mut truncated = text.chars().take(512).collect::<String>();
        if truncated.len() < text.len() {
            truncated.push('…');
        }
        truncated
    })
}

fn tool_name(item: &Value, namespace: &str) -> Option<String> {
    let tool = string(item, "tool")?;
    Some(string(item, namespace).map_or_else(|| tool.clone(), |name| format!("{name} · {tool}")))
}

fn file_paths(item: &Value) -> Option<String> {
    let changes = item["changes"].as_array()?;
    let mut paths =
        changes.iter().take(3).filter_map(|change| string(change, "path")).collect::<Vec<_>>();
    if let Some(remaining) = changes.len().checked_sub(3).filter(|remaining| *remaining > 0) {
        paths.push(format!("+{remaining} more"));
    }
    (!paths.is_empty()).then(|| paths.join(", "))
}
