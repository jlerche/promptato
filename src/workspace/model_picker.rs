use gpui_kit::component::{
    Disableable,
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
        let label = self.selected_model().map_or("Model", |model| model.name.as_str());
        let selection = self.window_preferences.model.clone();
        let models = match &self.workspace.models {
            Load::Ready(models) => Some(models.clone()),
            _ => None,
        };
        let loading = matches!(self.workspace.models, Load::Loading);
        let view = cx.weak_entity();
        button("model-picker", "Model", false)
            .label(label.to_owned())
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

    pub(super) fn selected_model(&self) -> Option<&Model> {
        let selected = self.window_preferences.model.as_ref()?;
        let Load::Ready(models) = &self.workspace.models else {
            return None;
        };
        models.iter().find(|model| &model.id == selected)
    }

    pub(super) fn saved_effort(&self, model: &Model) -> Option<&str> {
        let effort = self.window_preferences.model_efforts.get(&model.id)?;
        model.efforts.contains(effort).then_some(effort.as_str())
    }

    fn set_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        self.window_preferences.model = model;
        self.save_preferences();
        cx.notify();
    }

    fn set_effort(&mut self, model: &str, effort: Option<String>, cx: &mut Context<Self>) {
        if let Some(effort) = effort {
            self.window_preferences.model_efforts.insert(model.to_owned(), effort);
        } else {
            self.window_preferences.model_efforts.remove(model);
        }
        self.save_preferences();
        cx.notify();
    }

    pub(super) fn effort_picker(
        &self,
        disabled: bool,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let model = self.selected_model().filter(|model| !model.efforts.is_empty())?;
        let current = self.saved_effort(model).map(str::to_owned);
        let label = current.as_deref().or(model.default_effort.as_deref()).map_or_else(
            || "Thinking".into(),
            |effort| format!("Thinking: {}", effort_label(effort)),
        );
        let default = model.default_effort.as_deref().map_or_else(
            || "Model default".into(),
            |effort| format!("Model default ({})", effort_label(effort)),
        );
        let efforts = model.efforts.clone();
        let id = model.id.clone();
        let view = cx.weak_entity();
        Some(
            button("effort-picker", "Thinking effort", false)
                .label(label)
                .disabled(disabled)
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
                }),
        )
    }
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
