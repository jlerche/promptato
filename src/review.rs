use std::path::{Component, Path};

use serde_json::Value;

use gpui_kit::component::diff::DiffFile;

#[derive(Clone)]
pub struct Approval {
    pub id: Value,
    pub reason: Option<String>,
    pub paths: Vec<String>,
    pub files: Vec<DiffFile>,
    pub proposal: Value,
}

#[expect(
    clippy::similar_names,
    reason = "Diff and path variable names follow the protocol and unified diff format."
)]
pub fn file_patches(item: &Value, root: Option<&Path>) -> Vec<DiffFile> {
    item["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|change| {
            let (Some(path), Some(diff)) = (change["path"].as_str(), change["diff"].as_str())
            else {
                return Vec::new();
            };
            if let Ok(files) = DiffFile::parse(diff)
                && !files.is_empty()
            {
                return files;
            }

            // Codex records file items as individual hunks or file contents.
            // Attach unified headers for the Kit parser to recover file names and languages.
            let label = root
                .and_then(|root| Path::new(path).strip_prefix(root).ok())
                .and_then(Path::to_str)
                .unwrap_or(path)
                .trim_start_matches('/');
            if label.contains(['\n', '\r', '\t']) {
                return Vec::new();
            }
            let patch = match change["kind"]["type"].as_str() {
                Some("add" | "delete") => {
                    let added = change["kind"]["type"] == "add";
                    let count = diff.lines().count();
                    let mut patch = if added {
                        format!("--- /dev/null\n+++ b/{label}\n@@ -0,0 +1,{count} @@\n")
                    } else {
                        format!("--- a/{label}\n+++ /dev/null\n@@ -1,{count} +0,0 @@\n")
                    };
                    for line in diff.lines() {
                        patch.push(if added { '+' } else { '-' });
                        patch.push_str(line);
                        patch.push('\n');
                    }
                    patch
                }
                _ => format!("--- a/{label}\n+++ b/{label}\n{diff}"),
            };
            DiffFile::parse(&patch).unwrap_or_default()
        })
        .collect()
}

pub fn contains_changes(root: &Path, item: &Value) -> bool {
    item["changes"].as_array().is_some_and(|changes| {
        !changes.is_empty()
            && changes.iter().all(|change| {
                change["path"].as_str().is_some_and(|path| contains_path(root, path))
                    && match change["kind"]
                        .get("move_path")
                        .or_else(|| change["kind"].get("movePath"))
                    {
                        None | Some(Value::Null) => true,
                        Some(path) => path.as_str().is_some_and(|path| contains_path(root, path)),
                    }
            })
    })
}

fn contains_path(root: &Path, path: &str) -> bool {
    let path = Path::new(path);
    if path.as_os_str().is_empty() || path.components().any(|part| part == Component::ParentDir) {
        return false;
    }
    let path = root.join(path);
    if !path.starts_with(root) || path == root {
        return false;
    }
    // An existing ancestor may be a symlink. Resolve it before approving a new target.
    for ancestor in path.ancestors() {
        match ancestor.symlink_metadata() {
            Ok(_) => {
                return ancestor.canonicalize().is_ok_and(|target| target.starts_with(root));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    false
}
