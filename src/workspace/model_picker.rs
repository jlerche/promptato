use gpui_kit::component::{
    Disableable, Sizable, Size,
    button::ButtonVariants,
    menu::{DropdownMenu, PopupMenuItem},
};
use gpui_kit::{Context, IntoElement, WeakEntity};

use super::Load;
use crate::{Promptato, app_server::Model, button};

impl Promptato {
    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
    pub(super) fn model_picker(&self, disabled: bool, cx: &Context<Self>) -> impl IntoElement {
        let label = self
            .selected_model()
            .map(|model| model.name.as_str())
            .or_else(|| self.model_id())
            .unwrap_or("Codex default");
        let selection = if self.workspace.chat_model.is_none()
            && self.window_preferences.use_codex_default_model
        {
            None
        } else {
            self.model_id().map(str::to_owned)
        };
        let models = match &self.workspace.models {
            Load::Ready(models) => Some(models.clone()),
            _ => None,
        };
        let loading = matches!(self.workspace.models, Load::Loading);
        let view = cx.weak_entity();
        button("model-picker", "Model", false)
            .label(label.to_owned())
            .ghost()
            .compact()
            .with_size(Size::Small)
            .disabled(disabled)
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let default_view = view.clone();
                let mut menu = menu.item(
                    PopupMenuItem::new("Codex default").checked(selection.is_none()).on_click(
                        move |_, _, cx| {
                            let _ = default_view.update(cx, |view, cx| {
                                view.set_model(None, cx);
                            });
                        },
                    ),
                );
                if let Some(models) = &models {
                    for model in models {
                        let entry = model.clone();
                        let view = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(model.name.clone())
                                .checked(selection.as_ref() == Some(&model.id))
                                .on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |view, cx| {
                                        view.set_model(Some(entry.id.clone()), cx);
                                    });
                                }),
                        );
                    }
                } else if loading {
                    menu = menu.item(PopupMenuItem::new("Loading models…").disabled(true));
                } else {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new("Retry loading models").on_click(
                        move |_, _, cx| {
                            let _ = view.update(cx, |view, cx| {
                                view.load_models();
                                cx.notify();
                            });
                        },
                    ));
                }
                menu
            })
    }

    pub(super) fn model_id(&self) -> Option<&str> {
        if let Some(selection) = &self.workspace.chat_model {
            return selection.model.as_deref();
        }
        let saved = self.window_preferences.model.as_deref();
        let Load::Ready(models) = &self.workspace.models else {
            return saved;
        };
        new_chat_model(models, saved)
    }

    pub(super) fn request_model(&self) -> Option<&str> {
        if self.workspace.chat_model.is_none() && self.window_preferences.use_codex_default_model {
            return None;
        }
        self.model_id()
    }

    pub(super) fn current_effort(&self) -> Option<&str> {
        if let Some(selection) = &self.workspace.chat_model {
            selection.effort.as_deref()
        } else {
            let effort = self.window_preferences.model_efforts.get(self.request_model()?)?;
            self.selected_model()
                .is_none_or(|model| model.efforts.contains(effort))
                .then_some(effort.as_str())
        }
    }

    fn selected_model(&self) -> Option<&Model> {
        let selected = self.model_id()?;
        let Load::Ready(models) = &self.workspace.models else {
            return None;
        };
        models.iter().find(|model| model.id == selected)
    }

    pub(super) fn remember_chat_model_for_new_chats(&mut self) {
        if let Some(selection) = &self.workspace.chat_model
            && self.window_preferences.seed_chat_model(selection)
        {
            self.save_preferences();
        }
    }

    fn set_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        if let Some(selection) = &mut self.workspace.chat_model {
            if selection.model != model {
                selection.effort = model
                    .as_ref()
                    .and_then(|id| self.window_preferences.model_efforts.get(id))
                    .cloned();
                selection.model.clone_from(&model);
            } else if let Some(id) = &model {
                self.window_preferences.remember_model_effort(id.clone(), selection.effort.clone());
            }
        }
        self.window_preferences.use_codex_default_model = model.is_none();
        self.window_preferences.model = model;
        self.save_preferences();
        cx.notify();
    }

    fn set_effort(&mut self, model: &str, effort: Option<String>, cx: &mut Context<Self>) {
        if let Some(selection) = &mut self.workspace.chat_model {
            selection.effort.clone_from(&effort);
            if let Some(model) = &selection.model {
                self.window_preferences.model = Some(model.clone());
                self.window_preferences.use_codex_default_model = false;
            }
        }
        if effort.is_some() && self.workspace.chat_model.is_none() {
            self.window_preferences.model = Some(model.to_owned());
            self.window_preferences.use_codex_default_model = false;
        }
        self.window_preferences.remember_model_effort(model.to_owned(), effort);
        self.save_preferences();
        cx.notify();
    }

    pub(super) fn effort_picker(&self, disabled: bool, cx: &Context<Self>) -> impl IntoElement {
        let model = self.selected_model();
        let current = self.current_effort().map(str::to_owned);
        let default_effort = model.and_then(|model| model.default_effort.as_deref());
        let label = current.as_deref().or(default_effort).map_or_else(
            || "Thinking: Model default".into(),
            |effort| format!("Thinking: {}", effort_label(effort)),
        );
        let default = default_effort.map_or_else(
            || "Model default".into(),
            |effort| format!("Model default ({})", effort_label(effort)),
        );
        let efforts = model.map_or_else(Vec::new, |model| model.efforts.clone());
        let id = model
            .map(|model| model.id.as_str())
            .or_else(|| self.model_id())
            .unwrap_or_default()
            .to_owned();
        let view = cx.weak_entity();
        button("effort-picker", "Thinking effort", false)
            .label(label)
            .ghost()
            .compact()
            .with_size(Size::Small)
            .disabled(disabled || efforts.is_empty())
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu.item(effort_item(
                    default.clone(),
                    current.is_none(),
                    view.clone(),
                    id.clone(),
                    None,
                ));
                for effort in &efforts {
                    menu = menu.item(effort_item(
                        effort_label(effort),
                        current.as_ref() == Some(effort),
                        view.clone(),
                        id.clone(),
                        Some(effort.clone()),
                    ));
                }
                menu
            })
    }
}

fn new_chat_model<'a>(models: &'a [Model], saved: Option<&'a str>) -> Option<&'a str> {
    saved
        .filter(|id| models.iter().any(|model| model.id == *id))
        .or_else(|| models.iter().find(|model| model.is_default).map(|model| model.id.as_str()))
        .or_else(|| models.first().map(|model| model.id.as_str()))
}

fn effort_item(
    label: String,
    checked: bool,
    view: WeakEntity<Promptato>,
    id: String,
    effort: Option<String>,
) -> PopupMenuItem {
    PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
        let _ = view.update(cx, |view, cx| view.set_effort(&id, effort.clone(), cx));
    })
}

fn effort_label(effort: &str) -> String {
    match effort {
        "xhigh" => "Extra high".into(),
        value => {
            let mut chars = value.chars();
            chars.next().into_iter().flat_map(char::to_uppercase).chain(chars).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Model, new_chat_model};

    #[test]
    fn new_chat_prefers_saved_model_then_server_default() {
        let models = [
            Model {
                id: "first".into(),
                name: "First".into(),
                efforts: vec![],
                default_effort: None,
                is_default: false,
            },
            Model {
                id: "default".into(),
                name: "Default".into(),
                efforts: vec!["medium".into()],
                default_effort: Some("medium".into()),
                is_default: true,
            },
        ];
        assert_eq!(new_chat_model(&models, None), Some("default"));
        assert_eq!(new_chat_model(&models, Some("first")), Some("first"));
        assert_eq!(new_chat_model(&models, Some("retired")), Some("default"));
        assert_eq!(new_chat_model(&models[..1], None), Some("first"));
        assert_eq!(new_chat_model(&[], None), None);
    }
}
