use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use async_channel::{Receiver, Sender};
use futures_lite::future;

use gpui_kit::{App, Bounds, Pixels, Size, px, size};
use serde_json::{Value, json};

use crate::codex_profile::CodexProfile;

pub const MIN_SIZE: Size<Pixels> = Size { width: px(420.), height: px(360.) };

#[derive(Clone, Default)]
pub struct SidebarProject {
    pub pinned: bool,
    pub name: Option<String>,
}

#[derive(Clone)]
pub struct WindowPreferences {
    pub size: Size<Pixels>,
    pub sidebar_width: Pixels,
    pub maximized: bool,
    pub composer_vim: bool,
    pub codex_profile: CodexProfile,
    pub model: Option<String>,
    pub use_codex_default_model: bool,
    pub model_efforts: BTreeMap<String, String>,
    pub sidebar_projects: BTreeMap<String, SidebarProject>,
}

impl Default for WindowPreferences {
    fn default() -> Self {
        Self {
            size: size(px(960.), px(640.)),
            sidebar_width: px(208.),
            maximized: false,
            composer_vim: false,
            codex_profile: CodexProfile::Normal,
            model: None,
            use_codex_default_model: false,
            model_efforts: BTreeMap::new(),
            sidebar_projects: BTreeMap::new(),
        }
    }
}

impl WindowPreferences {
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "GPUI stores window dimensions as f32; the saved dimensions are range checked first."
    )]
    pub fn load() -> Self {
        let Some(value) = path()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            return Self::default();
        };
        let (Some(width), Some(height)) = (value["width"].as_f64(), value["height"].as_f64())
        else {
            return Self::default();
        };
        if !(1. ..=100_000.).contains(&width) || !(1. ..=100_000.).contains(&height) {
            return Self::default();
        }
        Self {
            size: size(px(width as f32), px(height as f32)),
            sidebar_width: px(
                value["sidebar_width"].as_f64().unwrap_or(208.).clamp(150., 440.) as f32
            ),
            maximized: value["maximized"].as_bool().unwrap_or(false),
            composer_vim: value["composer_vim"].as_bool().unwrap_or(false),
            model: value["model"].as_str().map(str::to_owned),
            use_codex_default_model: value["use_codex_default_model"].as_bool().unwrap_or(false),
            model_efforts: serde_json::from_value(value["model_efforts"].clone())
                .unwrap_or_default(),
            sidebar_projects: value["sidebar_projects"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(key, entry)| {
                    (
                        key.clone(),
                        SidebarProject {
                            pinned: entry["pinned"].as_bool().unwrap_or(false),
                            name: entry["name"].as_str().map(str::to_owned),
                        },
                    )
                })
                .collect(),
            codex_profile: if value["isolated_codex_profile"].as_bool().unwrap_or(false) {
                CodexProfile::Isolated
            } else {
                CodexProfile::Normal
            },
        }
    }

    pub fn seed_chat_model(&mut self, selection: &crate::app_server::ChatModel) -> bool {
        if self.model.is_some() || self.use_codex_default_model {
            return false;
        }
        let Some(model) = &selection.model else { return false };
        self.model = Some(model.clone());
        self.remember_model_effort(model.clone(), selection.effort.clone());
        true
    }

    pub fn remember_model_effort(&mut self, model: String, effort: Option<String>) {
        if model.is_empty() {
            return;
        }
        if let Some(effort) = effort {
            self.model_efforts.insert(model, effort);
        } else {
            self.model_efforts.remove(&model);
        }
    }

    pub fn bounds(&self, cx: &App) -> Bounds<Pixels> {
        let mut size =
            size(self.size.width.max(MIN_SIZE.width), self.size.height.max(MIN_SIZE.height));
        if let Some(display) = cx.primary_display() {
            let display = display.bounds().size;
            size.width = size.width.min(display.width);
            size.height = size.height.min(display.height);
        }
        Bounds::centered(None, size, cx)
    }

    fn save(self) -> anyhow::Result<()> {
        let Some(path) = path() else {
            return Ok(());
        };
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)?;
        }
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        let sidebar_projects = self
            .sidebar_projects
            .into_iter()
            .map(|(key, entry)| (key, json!({"pinned": entry.pinned, "name": entry.name})))
            .collect::<serde_json::Map<_, _>>();
        let data = json!({
            "width": self.size.width.to_f64(),
            "height": self.size.height.to_f64(),
            "maximized": self.maximized,
            "composer_vim": self.composer_vim,
            "sidebar_width": self.sidebar_width.to_f64(),
            "model": self.model,
            "use_codex_default_model": self.use_codex_default_model,
            "model_efforts": self.model_efforts,
            "sidebar_projects": sidebar_projects,
            "isolated_codex_profile": self.codex_profile == CodexProfile::Isolated,
        });
        fs::write(&temporary, serde_json::to_vec_pretty(&data)?)?;
        fs::rename(temporary, path)?;
        Ok(())
    }
}

fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("promptato").join("window.json"))
}

pub enum SaveWindow {
    Changed(WindowPreferences),
    Close(WindowPreferences, Sender<()>),
}

pub async fn save_changes(changes: Receiver<SaveWindow>) {
    while let Ok(mut change) = changes.recv().await {
        loop {
            match change {
                SaveWindow::Close(preferences, saved) => {
                    save_and_report(preferences);
                    let _ = saved.try_send(());
                    return;
                }
                SaveWindow::Changed(preferences) => {
                    let next = future::race(async { changes.recv().await.ok() }, async {
                        async_io::Timer::after(Duration::from_millis(200)).await;
                        None
                    })
                    .await;
                    let Some(next) = next else {
                        save_and_report(preferences);
                        break;
                    };
                    change = next;
                }
            }
        }
    }
}

fn save_and_report(preferences: WindowPreferences) {
    if let Err(error) = preferences.save() {
        eprintln!("Could not save Promptato window preferences: {error:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::WindowPreferences;
    use crate::app_server::ChatModel;

    #[test]
    fn model_from_reopened_chat_seeds_new_chats_without_replacing_preferences() {
        let chat = ChatModel { model: Some("previous".into()), effort: Some("high".into()) };
        let mut preferences = WindowPreferences::default();
        assert!(preferences.seed_chat_model(&chat));
        assert_eq!(preferences.model.as_deref(), Some("previous"));
        assert_eq!(preferences.model_efforts.get("previous").map(String::as_str), Some("high"));

        let other = ChatModel { model: Some("other".into()), effort: None };
        assert!(!preferences.seed_chat_model(&other));
        let mut defaults =
            WindowPreferences { use_codex_default_model: true, ..WindowPreferences::default() };
        assert!(!defaults.seed_chat_model(&chat));
    }
}
