use std::path::PathBuf;

use serde_json::{Value, json};

#[derive(Clone)]
pub struct CodexProject {
    pub id: String,
    pub name: String,
    pub roots: Vec<PathBuf>,
}

impl CodexProject {
    pub fn scope(&self) -> ChatScope {
        ChatScope::Project { id: self.id.clone(), roots: self.roots.clone() }
    }

    pub fn from_rpc(item: &Value) -> Option<Self> {
        Some(Self {
            id: item["id"].as_str()?.into(),
            name: item["name"].as_str()?.into(),
            roots: item["roots"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|root| root["path"].as_str().map(PathBuf::from))
                .collect(),
        })
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub enum ChatScope {
    All,
    Folder(PathBuf),
    Project { id: String, roots: Vec<PathBuf> },
}

pub const RECENT_CHAT_LIMIT: usize = 30;

impl ChatScope {
    pub fn unassigned_params(&self) -> Option<Value> {
        let Self::Project { roots, .. } = self else {
            return None;
        };
        (!roots.is_empty()).then(|| json!({
            "limit": RECENT_CHAT_LIMIT, "sortKey": "updated_at", "projectId": null, "cwd": roots, "useStateDbOnly": true,
        }))
    }

    pub fn list_params(&self) -> Value {
        let mut params = json!({"limit": RECENT_CHAT_LIMIT, "sortKey": "updated_at"});
        match self {
            Self::All => {}
            Self::Folder(path) => {
                params["cwd"] = json!(path);
                params["useStateDbOnly"] = json!(true);
            }
            Self::Project { id, .. } => {
                params["projectId"] = json!(id);
                params["useStateDbOnly"] = json!(true);
            }
        }
        params
    }
}
