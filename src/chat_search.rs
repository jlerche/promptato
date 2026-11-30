use std::path::PathBuf;

use serde_json::Value;

use crate::chat_provider::ChatProvider;

pub enum Request {
    Results { token: u64, query: String, cursor: Option<String>, archived: bool },
    Occurrence { token: u64, thread: String, query: String },
    Cancel,
}

#[derive(Clone)]
pub struct Hit {
    pub provider: ChatProvider,
    pub id: String,
    pub title: String,
    pub cwd: Option<PathBuf>,
    pub snippet: Option<String>,
}

pub enum Response {
    Content {
        token: u64,
        hits: Vec<Hit>,
        next_cursor: Option<String>,
        append: bool,
        error: Option<String>,
    },
    Titles {
        token: u64,
        hits: Vec<Hit>,
    },
    Occurrence {
        token: u64,
        item_id: Option<String>,
    },
}

pub fn hits(result: &Value, content: bool, provider: ChatProvider) -> Vec<Hit> {
    result["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let thread = if content { &entry["thread"] } else { entry };
            let id = thread["id"].as_str()?;
            let title = [&thread["name"], &thread["preview"]]
                .into_iter()
                .filter_map(Value::as_str)
                .find(|text| !text.trim().is_empty())
                .unwrap_or("Untitled chat");
            Some(Hit {
                provider,
                id: id.into(),
                title: title.split_whitespace().collect::<Vec<_>>().join(" "),
                cwd: thread["cwd"].as_str().map(PathBuf::from),
                snippet: entry["snippet"].as_str().map(str::to_owned),
            })
        })
        .collect()
}
