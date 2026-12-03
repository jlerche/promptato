//! Promptato desktop application.
mod app_server;
mod attachments;
mod browser;
mod chat_provider;
mod chat_search;
mod chrome;
mod codex_profile;
mod codex_projects;
mod composer_vim;
mod projects;
mod review;
mod search_view;
mod window_preferences;
mod workspace;

use app_server::{Action, Status, VERIFICATION_URL};
use chrome::{
    ACCENT, BACKGROUND, BORDER, HOVER, MUTED, Menu, SURFACE, TEXT, TITLE_HEIGHT, WindowCommand,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{
    ClipboardItem, Context, Decorations, Div, Entity, FocusHandle, FontWeight, MouseButton, Task,
    Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowOptions, deferred,
    div, prelude::*, px, rgb,
};

struct Promptato {
    status: Status,
    workspace: workspace::Workspace,
    vim: vimcore::state::VimState,
    composer: Entity<TextareaState>,
    goal_input: Entity<InputState>,
    search: search_view::SearchView,
    menu: Option<Menu>,
    focus: FocusHandle,
    code_copied: bool,
    actions: Option<async_channel::Sender<Action>>,
    backend: Option<Task<()>>,
    shutdown: Option<async_channel::Sender<()>>,
    closing: bool,
    window_saved: bool,
    window_saves: async_channel::Sender<window_preferences::SaveWindow>,
    window_preferences: window_preferences::WindowPreferences,
    active_profile: codex_profile::CodexProfile,
}

impl Promptato {
    fn new(
        window: &mut Window,
        window_preferences: window_preferences::WindowPreferences,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .placeholder("Message Codex")
                .submit_on_enter(true)
        });
        cx.subscribe_in(&composer, window, |view, _, event, window, cx| match event {
            InputEvent::PressEnter { shift: false, .. } => view.submit_prompt(window, cx),
            InputEvent::Change => {
                view.clear_prediction();
                cx.notify();
            }
            _ => {}
        })
        .detach();
        Self::bind_composer_vim(cx);
        let goal_input = cx.new(|cx| InputState::new(window, cx).placeholder("Describe the goal"));
        let (window_saves, changes) = async_channel::unbounded();
        cx.background_executor().spawn(window_preferences::save_changes(changes)).detach();
        let mut view = Self {
            status: Status::Connecting,
            workspace: workspace::Workspace::default(),
            vim: vimcore::state::VimState::new(),
            composer,
            goal_input,
            search: search_view::SearchView::new(window, cx),
            menu: None,
            focus: cx.focus_handle(),
            code_copied: false,
            actions: None,
            backend: None,
            shutdown: None,
            closing: false,
            window_saved: false,
            window_saves,
            active_profile: window_preferences.codex_profile,
            window_preferences,
        };
        window.focus(&view.focus, cx);
        view.connect(window, cx);
        cx.observe_window_bounds(window, |view, window, _| view.save_window_resize(window))
            .detach();
        cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                view.refresh_connections_on_return(cx);
            }
        })
        .detach();
        let handle = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            handle.update(cx, |view, cx| view.close(window, cx)).is_err()
        });
        view
    }

    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
    fn connect(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.status = Status::Connecting;
        self.workspace = workspace::Workspace::default();
        let (actions, commands) = async_channel::bounded(4);
        let (statuses, updates) = async_channel::unbounded();
        let (shutdown, closing) = async_channel::bounded(1);
        self.shutdown = Some(shutdown.clone());
        self.actions = Some(actions);
        self.backend = Some(cx.background_executor().spawn(app_server::run(
            self.active_profile,
            commands,
            closing,
            statuses,
        )));

        cx.spawn_in(window, async move |view, cx| {
            while let Ok(update) = updates.recv().await {
                if cx
                    .update(|window, cx| {
                        view.update(cx, |view, cx| view.apply_update(update, window, cx))
                    })
                    .is_err()
                {
                    break;
                }
            }
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, _| {
                    if view.shutdown.as_ref().is_some_and(|current| current.same_channel(&shutdown))
                    {
                        view.shutdown = None;
                        if view.closing && view.window_saved {
                            window.remove_window();
                        }
                    }
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn track_window_size(&mut self, window: &Window) {
        self.window_preferences.maximized = window.is_maximized();
        if !self.window_preferences.maximized
            && let WindowBounds::Windowed(bounds) = window.inner_window_bounds()
        {
            self.window_preferences.size = bounds.size;
        }
    }

    fn save_window_resize(&mut self, window: &Window) {
        if self.closing {
            return;
        }
        let before = (self.window_preferences.size, self.window_preferences.maximized);
        self.track_window_size(window);
        if before != (self.window_preferences.size, self.window_preferences.maximized) {
            self.save_preferences();
        }
    }

    fn save_preferences(&self) {
        let _ = self
            .window_saves
            .try_send(window_preferences::SaveWindow::Changed(self.window_preferences.clone()));
    }

    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
    fn close(&mut self, window: &Window, cx: &Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.track_window_size(window);
        let (done, saved) = async_channel::bounded(1);
        let _ = self
            .window_saves
            .try_send(window_preferences::SaveWindow::Close(self.window_preferences.clone(), done));
        if let Some(shutdown) = &self.shutdown {
            shutdown.close();
        }

        cx.spawn_in(window, async move |view, cx| {
            let _ = saved.recv().await;
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, _| {
                    view.window_saved = true;
                    if view.shutdown.is_none() {
                        window.remove_window();
                    }
                });
            });
        })
        .detach();
    }

    fn window_command(&mut self, command: WindowCommand, window: &mut Window, cx: &Context<Self>) {
        if matches!(command, WindowCommand::Close) {
            self.close(window, cx);
        } else {
            command.run(window);
        }
    }

    fn dismiss_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    #[expect(
        clippy::excessive_nesting,
        reason = "Existing callback and protocol branches stay together during lint adoption."
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "Keep the existing control flow together while adopting the lint policy."
    )]
    fn title_bar(&self, window: &Window, cx: &Context<Self>) -> Div {
        let client_decorated = matches!(window.window_decorations(), Decorations::Client { .. });
        let controls = window.window_controls();
        let maximized = window.is_maximized();
        let mut bar = div()
            .relative()
            .h(px(TITLE_HEIGHT))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .border_b_1()
            .border_color(rgb(BORDER))
            .text_sm()
            .when(matches!(self.status, Status::SignedIn { .. }), |bar| {
                bar.child(self.sidebar_toggle(cx))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .child(div().size(px(9.)).rounded_sm().bg(rgb(ACCENT)))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Promptato")),
            );

        for menu in [Menu::File, Menu::Window] {
            let is_open = self.menu == Some(menu);
            let trigger = div()
                .id(menu.label())
                .flex()
                .h_full()
                .items_center()
                .px_3()
                .text_color(rgb(if is_open { TEXT } else { MUTED }))
                .hover(|style| style.bg(rgb(HOVER)).text_color(rgb(TEXT)))
                .when(is_open, |trigger| trigger.bg(rgb(HOVER)))
                .on_click(cx.listener(move |view, _, window, cx| {
                    window.focus(&view.focus, cx);
                    view.menu = (!is_open).then_some(menu);
                    cx.notify();
                }));

            let mut group = div().relative().h_full().child(trigger.child(menu.label()));
            if is_open {
                let mut popup = div()
                    .absolute()
                    .top(px(TITLE_HEIGHT + 4.))
                    .left_0()
                    .w(px(184.))
                    .occlude()
                    .p_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(SURFACE))
                    .shadow_lg();
                let commands = match menu {
                    Menu::File => &[WindowCommand::Close][..],
                    Menu::Window => &[WindowCommand::Minimize, WindowCommand::Maximize][..],
                };
                for &command in commands {
                    if matches!(command, WindowCommand::Minimize) && !controls.minimize
                        || matches!(command, WindowCommand::Maximize) && !controls.maximize
                    {
                        continue;
                    }
                    let label = command.label(maximized);
                    popup = popup.child(
                        div()
                            .id(label)
                            .px_3()
                            .py_2()
                            .rounded_sm()
                            .hover(|style| style.bg(rgb(HOVER)))
                            .child(label)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.dismiss_menu(cx);
                                view.window_command(command, window, cx);
                            })),
                    );
                }
                group = group.child(deferred(popup));
            }
            bar = bar.child(group);
        }

        bar = bar.child(div().flex_1().h_full().when(client_decorated, |area| {
            area.on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &gpui_kit::MouseDownEvent, window, cx| {
                    view.dismiss_menu(cx);
                    if event.click_count == 2 && window.window_controls().maximize {
                        window.zoom_window();
                    } else {
                        window.start_window_move();
                    }
                }),
            )
            .on_mouse_down(MouseButton::Right, |event, window, _| {
                window.show_window_menu(event.position);
            })
        }));

        if client_decorated {
            for (command, supported) in [
                (WindowCommand::Minimize, controls.minimize),
                (WindowCommand::Maximize, controls.maximize),
                (WindowCommand::Close, true),
            ] {
                if supported {
                    bar = bar.child(command.button(maximized).on_click(cx.listener(
                        move |view, _, window, cx| {
                            view.dismiss_menu(cx);
                            view.window_command(command, window, cx);
                        },
                    )));
                }
            }
        }
        bar
    }

    fn queue(&self, action: Action) -> bool {
        self.actions.as_ref().is_some_and(|actions| actions.try_send(action).is_ok())
    }

    fn send(&mut self, action: Action, status: Status, cx: &mut Context<Self>) {
        if self.queue(action) {
            self.status = status;
            cx.notify();
        }
    }
}

fn button(id: impl Into<gpui_kit::ElementId>, label: &'static str, primary: bool) -> Button {
    let button = Button::new(id).label(label);
    if primary { button.primary() } else { button.secondary() }
}

impl Promptato {
    #[expect(
        clippy::too_many_lines,
        reason = "Keep the existing control flow together while adopting the lint policy."
    )]
    fn account_setup(&self, cx: &Context<Self>) -> Div {
        let content = match &self.status {
            Status::Connecting => div().child("Connecting to Codex…"),
            Status::SignedOut(notice) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_4()
                .when_some(notice.clone(), |content, notice| {
                    content.child(div().text_sm().text_color(rgb(MUTED)).child(notice))
                })
                .child(button("sign-in", "Sign in with ChatGPT", true).on_click(
                    cx.listener(|view, _, _, cx| view.send(Action::SignIn, Status::Starting, cx)),
                )),
            Status::Starting => div().child("Requesting a device code…"),
            Status::Verify { code } => {
                let copy_label = if self.code_copied { "Copied" } else { "Copy code" };
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_4()
                    .child("Enter this code on the ChatGPT verification page.")
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(HOVER))
                            .text_color(rgb(ACCENT))
                            .text_2xl()
                            .child(code.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_center()
                            .gap_2()
                            .child(
                                button("verify", "Open verification page", true)
                                    .on_click(|_, _, cx| cx.open_url(VERIFICATION_URL)),
                            )
                            .child(button("copy-code", copy_label, false).on_click(cx.listener(
                                |view, _, _, cx| {
                                    if let Status::Verify { code } = &view.status {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            code.clone(),
                                        ));
                                        view.code_copied = true;
                                        cx.notify();
                                    }
                                },
                            )))
                            .child(button("cancel", "Cancel", false).on_click(cx.listener(
                                |view, _, _, cx| view.send(Action::Cancel, Status::Canceling, cx),
                            ))),
                    )
            }
            Status::Canceling => div().child("Canceling sign-in…"),
            Status::SignedIn { .. } => unreachable!("signed-in account renders the workspace"),
            Status::Disconnected(error) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_4()
                .child(div().text_sm().child(error.clone()))
                .child(
                    button("retry", "Reconnect", true)
                        .on_click(cx.listener(|view, _, window, cx| view.connect(window, cx))),
                ),
        };

        div().size_full().flex().items_center().justify_center().p_6().child(
            div()
                .w_full()
                .max_w(px(480.))
                .flex()
                .flex_col()
                .items_center()
                .text_center()
                .gap_5()
                .child(div().text_2xl().font_weight(FontWeight::SEMIBOLD).child("ChatGPT account"))
                .child(content)
                .when(
                    matches!(self.status, Status::SignedOut(_) | Status::Disconnected(_)),
                    |container| container.child(self.profile_picker(cx)),
                ),
        )
    }
}

impl Render for Promptato {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = match &self.status {
            Status::SignedIn { email, plan } => {
                self.workspace(email, plan, window, cx).into_any_element()
            }
            _ => self.account_setup(cx).into_any_element(),
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .on_action(cx.listener(|view, _: &search_view::OpenSearch, window, cx| {
                view.show_search(window, cx);
            }))
            .on_action(cx.listener(|view, _: &search_view::NewChat, window, cx| {
                view.shortcut_new_chat(window, cx);
            }))
            .on_action(
                cx.listener(|view, _: &search_view::ToggleSidebar, _, cx| view.toggle_sidebar(cx)),
            )
            .on_action(cx.listener(|view, _: &search_view::OpenSettings, window, cx| {
                view.shortcut_settings(window, cx);
            }))
            .on_action(cx.listener(|view, _: &search_view::CloseWindow, window, cx| {
                view.close(window, cx);
            }))
            .on_action(cx.listener(|view, _: &search_view::FocusComposer, window, cx| {
                view.focus_composer(window, cx);
            }))
            .on_action(cx.listener(|view, _: &search_view::StopTurn, _, cx| view.stop_turn(cx)))
            .on_action(
                cx.listener(|view, _: &search_view::ToggleChanges, _, cx| view.toggle_changes(cx)),
            )
            .on_key_down(cx.listener(|view, event: &gpui_kit::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    view.dismiss_menu(cx);
                }
            }))
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .child(self.title_bar(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            view.dismiss_menu(cx);
                        }),
                    )
                    .child(page),
            )
            .when(self.search.open, |root| root.child(self.search_overlay(cx)))
    }
}

#[expect(
    clippy::excessive_nesting,
    reason = "Existing callback and protocol branches stay together during lint adoption."
)]
fn main() {
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(|cx| {
        gpui_kit::init(cx);
        search_view::bind_keys(cx);
        Theme::change(ThemeMode::Light, None, cx);
        let load =
            cx.background_executor().spawn(async { window_preferences::WindowPreferences::load() });
        cx.spawn(async move |cx| {
            let preferences = load.await;
            cx.update(|cx| {
                let bounds = preferences.bounds(cx);
                let mut preferences = preferences;
                preferences.size = bounds.size;
                if let Err(error) = gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        window_decorations: Some(WindowDecorations::Client),
                        window_background: WindowBackgroundAppearance::Transparent,
                        window_min_size: Some(window_preferences::MIN_SIZE),
                        app_id: Some("com.github.jlerche.promptato".into()),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        window.set_window_title("Promptato");
                        if preferences.maximized {
                            // The window manager can maximize the window once its surface is mapped.
                            window.on_next_frame(|window, _| {
                                if !window.is_maximized() {
                                    window.zoom_window();
                                }
                            });
                        }
                        cx.new(|cx| Promptato::new(window, preferences, cx))
                    },
                ) {
                    eprintln!("Could not open Promptato: {error:#}");
                    cx.quit();
                    return;
                }
                cx.activate(true);
            });
        })
        .detach();
    });
}
