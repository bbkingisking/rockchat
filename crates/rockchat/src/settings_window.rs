//! The settings window, laid out after Zed's: a sidebar with a search field
//! and the pages, and the page's settings as rows. Each row has its name,
//! a short description under it, and its control on the right; a setting
//! changed from its default gets a button that puts the default back.
//! While something is typed in the search, the rows matching it are shown
//! from every page.
//!
//! One window at most: asking again brings it to the front.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::settings::{
    self, Appearance, Closing, FONT_SIZES, ReduceMotion, SendWith, Settings, TimeFormat,
    Updates as UpdatesChoice,
};
use crate::state::State;
use crate::updates::{self, Status, Updater};
use crate::workspace::Workspace;
use jiff::{Timestamp, tz::TimeZone};

/// The width of a row of choices (System / Light / Dark), whatever their
/// names: each gets an equal share, and a name too long for it is cut
/// short with "…".
const CHOICES_WIDTH: Pixels = px(216.);

/// The key that sends when Enter doesn't.
const SEND_KEY: &str = if cfg!(target_os = "macos") {
    "⌘Enter"
} else {
    "Ctrl+Enter"
};

/// One of a row of choices; the selected one is filled with the theme's
/// primary color. (The My account window's are the same.)
pub fn choice(name: &'static str, selected: bool, cx: &App) -> Button {
    let theme = cx.theme();
    Button::new(name)
        .flex_1()
        .min_w_0()
        .label(name)
        .selected(selected)
        .when(selected, |button| {
            button
                .bg(theme.primary)
                .border_color(theme.primary)
                .text_color(theme.primary_foreground)
        })
}

/// The open settings window, if there is one.
struct Open(AnyWindowHandle);

impl Global for Open {}

/// The page to show next, asked for from outside (the menu's Check for
/// Updates…): taken by a window as it opens, or by the open one.
struct ShowPage(Option<Page>);

impl Global for ShowPage {}

/// Opens the settings window on the Updates page (or brings it to the
/// front, turned to that page).
pub fn show_updates(cx: &mut App) {
    cx.set_global(ShowPage(Some(Page::Updates)));
    crate::workspace::open_settings(cx);
}

/// Opens the settings window, or brings it to the front if it's open.
/// `workspace` gives the server's own settings (its logo); they're left
/// out while logged out.
pub fn open(workspace: WeakEntity<Workspace>, cx: &mut App) {
    if let Some(Open(handle)) = cx.try_global::<Open>()
        && cx
            .update_window(*handle, |_, window, _| window.activate_window())
            .is_ok()
    {
        log::debug!("settings window: already open, bringing it to the front");
        return;
    }
    log::debug!("settings window: opening");
    let size = size(px(820.), px(560.));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
        titlebar: Some(TitlebarOptions {
            title: Some("Settings".into()),
            ..Default::default()
        }),
        window_min_size: Some(gpui_kit::size(px(560.), px(360.))),
        // On Linux, a window with a parent (the main one): tiling compositors
        // like sway float it instead of tiling it. On macOS, `Floating` would
        // keep it above every app, so there it's a normal window.
        kind: if cfg!(target_os = "macos") {
            WindowKind::Normal
        } else {
            WindowKind::Floating
        },
        ..Default::default()
    };
    let opening = open_window(options, cx, move |window, cx| {
        cx.new(|cx| SettingsWindow::new(workspace, window, cx))
    });
    cx.spawn(async move |cx| match opening.await {
        Ok((handle, _)) => cx.update(|cx| cx.set_global(Open(handle))),
        Err(error) => log::warn!("couldn't open the settings window: {error}"),
    })
    .detach();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Appearance,
    Window,
    Keyboard,
    Updates,
}

impl Page {
    const ALL: [Page; 4] = [
        Page::Appearance,
        Page::Window,
        Page::Keyboard,
        Page::Updates,
    ];

    fn name(self) -> &'static str {
        match self {
            Page::Appearance => "Appearance",
            Page::Window => "Window",
            Page::Keyboard => "Keyboard",
            Page::Updates => "Updates",
        }
    }
}

/// Every setting the window shows, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Setting {
    Appearance,
    TextSize,
    ReduceMotion,
    TimeFormat,
    CodeColors,
    Closing,
    SendWith,
    VimMode,
    ServerLogo,
    Updates,
    AutoUpdates,
}

impl Setting {
    const ALL: [Setting; 11] = [
        Setting::TextSize,
        Setting::Appearance,
        Setting::ReduceMotion,
        Setting::TimeFormat,
        Setting::CodeColors,
        Setting::ServerLogo,
        Setting::Closing,
        Setting::SendWith,
        Setting::VimMode,
        Setting::Updates,
        Setting::AutoUpdates,
    ];

    fn page(self) -> Page {
        match self {
            Setting::Appearance
            | Setting::TextSize
            | Setting::ReduceMotion
            | Setting::TimeFormat
            | Setting::CodeColors
            | Setting::ServerLogo => Page::Appearance,
            Setting::Closing => Page::Window,
            Setting::SendWith | Setting::VimMode => Page::Keyboard,
            Setting::Updates | Setting::AutoUpdates => Page::Updates,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Setting::Appearance => "Theme",
            Setting::TextSize => "Text size",
            Setting::ReduceMotion => "Reduce motion",
            Setting::TimeFormat => "Time format",
            Setting::CodeColors => "Code colors",
            Setting::Closing => "Closing the window",
            Setting::SendWith => "Send messages with",
            Setting::VimMode => "Vim mode",
            Setting::ServerLogo => "Server logo",
            Setting::Updates => "Check for updates",
            Setting::AutoUpdates => "Automatic updates",
        }
    }

    /// The muted line under the title.
    fn description(self) -> String {
        match self {
            Setting::Appearance => "Light or dark, or follow the system.".into(),
            Setting::TextSize => {
                "The text size in pixels; spacing, bubbles and icons follow it.".into()
            }
            Setting::ReduceMotion => "Keep animated emoji, pictures and transitions still. \
                 System follows the OS's Reduce motion."
                .into(),
            Setting::Closing => {
                let stays = if cfg!(target_os = "macos") {
                    "in the Dock"
                } else {
                    "in the tray (if there is one)"
                };
                format!(
                    "What should happen after the last window is closed. Keep running: \
                     rockchat stays {stays}. Quit: rockchat exits when its last window is \
                     closed."
                )
            }
            Setting::TimeFormat => "2:05 PM or 14:05, or follow the system.".into(),
            Setting::CodeColors => "Syntax highlighting for code blocks.".into(),
            Setting::SendWith => {
                format!("Shift+Enter starts a new line; with {SEND_KEY}, Enter does too.")
            }
            Setting::VimMode => "Vim keys outside the composer; ? lists them.".into(),
            Setting::ServerLogo => "An animated logo that plays on loop while hovered.".into(),
            // "Last checked" follows, where it's drawn (see `last_checked`).
            Setting::Updates => format!("Current version: {}.", updates::current()),
            Setting::AutoUpdates => "Notify: Automatically install updates and prompt for an \
                 application restart. Quiet: Automatically install updates in the background, \
                 without any UI notifications. Off: Never automatically check or install updates."
                .into(),
        }
    }

    /// Whether the search `query` (lowercase) finds it: in its title, its
    /// description or its page's name.
    fn matches(self, query: &str) -> bool {
        [
            self.title().to_lowercase(),
            self.description().to_lowercase(),
            self.page().name().to_lowercase(),
        ]
        .iter()
        .any(|text| text.contains(query))
    }
}

pub struct SettingsWindow {
    page: Page,
    search: Entity<InputState>,
    /// What's typed in the search, lowercase and trimmed.
    query: String,
    workspace: WeakEntity<Workspace>,
    /// The window's own focus, given at opening: keys reach it (Escape
    /// closes) before anything inside is clicked.
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl SettingsWindow {
    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let page = cx
            .try_global::<ShowPage>()
            .and_then(|show| show.0)
            .unwrap_or(Page::Appearance);
        cx.set_global(ShowPage(None));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings…"));
        let mut subscriptions = vec![
            cx.subscribe_in(&search, window, |this, search, event, _, cx| {
                if let InputEvent::Change = event {
                    this.query = search.read(cx).value().trim().to_lowercase();
                    log::debug!("settings window: searching for {:?}", this.query);
                    cx.notify();
                }
            }),
            // The file may have been edited meanwhile: read it again, here
            // as in the main window.
            cx.observe_window_activation(window, |_, window, cx| {
                if window.is_window_active() {
                    settings::reload(window, cx);
                }
            }),
            cx.observe(&settings::store(cx), |_, _, cx| cx.notify()),
            // Follow the OS's light or dark when the theme does.
            cx.observe_window_appearance(window, |_, window, cx| settings::apply(window, cx)),
            // Asked to turn to a page while open.
            cx.observe_global::<ShowPage>(|this, cx| {
                if let Some(page) = cx.global::<ShowPage>().0 {
                    this.page = page;
                    this.query.clear();
                    cx.set_global(ShowPage(None));
                    cx.notify();
                }
            }),
        ];
        // The updater's progress shows on its page.
        if let Some(updater) = Updater::get(cx) {
            subscriptions.push(cx.observe(&updater, |_, _, cx| cx.notify()));
        }
        // The logo's state lives in the workspace: redraw when it changes.
        if let Some(entity) = workspace.upgrade() {
            subscriptions.push(cx.observe(&entity, |_, _, cx| cx.notify()));
            let logo = entity.read(cx).server_logo().clone();
            subscriptions.push(cx.observe(&logo, |_, _, cx| cx.notify()));
        }
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            focus,
            page,
            search,
            query: String::new(),
            workspace,
            _subscriptions: subscriptions,
        }
    }

    /// The settings shown for the search, or for the page if nothing's typed.
    fn shown(&self, cx: &App) -> Vec<Setting> {
        // The logo is the server's: only while logged in.
        let logged_in = self.workspace.upgrade().is_some();
        // Choosing how updates come means nothing to a copy that doesn't
        // update itself (the Version row says why).
        let updating = Updater::get(cx).is_some_and(|u| u.read(cx).unavailable().is_none());
        Setting::ALL
            .into_iter()
            .filter(|setting| logged_in || *setting != Setting::ServerLogo)
            .filter(|setting| updating || *setting != Setting::AutoUpdates)
            .filter(|setting| {
                if self.query.is_empty() {
                    setting.page() == self.page
                } else {
                    setting.matches(&self.query)
                }
            })
            .collect()
    }

    fn is_modified(&self, setting: Setting, cx: &App) -> bool {
        let settings = Settings::get(cx);
        let defaults = Settings::defaults();
        match setting {
            Setting::Appearance => settings.appearance != defaults.appearance,
            Setting::TextSize => settings.font_size != defaults.font_size,
            Setting::ReduceMotion => settings.reduce_motion != defaults.reduce_motion,
            Setting::Closing => settings.closing != defaults.closing,
            Setting::TimeFormat => settings.time_format != defaults.time_format,
            Setting::CodeColors => settings.code_colors != defaults.code_colors,
            Setting::SendWith => settings.send_with != defaults.send_with,
            Setting::VimMode => settings.vim_mode != defaults.vim_mode,
            Setting::ServerLogo => self
                .workspace
                .upgrade()
                .is_some_and(|workspace| workspace.read(cx).logo_length(cx).is_some()),
            Setting::Updates => false,
            Setting::AutoUpdates => settings.updates != defaults.updates,
        }
    }

    /// Puts the setting's default back.
    fn reset(&self, setting: Setting, window: &mut Window, cx: &mut App) {
        log::debug!("settings window: resetting {}", setting.title());
        let defaults = Settings::defaults();
        match setting {
            Setting::Appearance => {
                Settings::update(window, cx, |s| s.appearance = defaults.appearance)
            }
            Setting::TextSize => Settings::update(window, cx, |s| s.font_size = defaults.font_size),
            Setting::ReduceMotion => {
                Settings::update(window, cx, |s| s.reduce_motion = defaults.reduce_motion)
            }
            Setting::Closing => Settings::update(window, cx, |s| s.closing = defaults.closing),
            Setting::TimeFormat => {
                Settings::update(window, cx, |s| s.time_format = defaults.time_format)
            }
            Setting::CodeColors => {
                Settings::update(window, cx, |s| s.code_colors = defaults.code_colors)
            }
            Setting::SendWith => Settings::update(window, cx, |s| s.send_with = defaults.send_with),
            Setting::VimMode => Settings::update(window, cx, |s| s.vim_mode = defaults.vim_mode),
            Setting::ServerLogo => {
                _ = self
                    .workspace
                    .update(cx, |workspace, cx| workspace.remove_server_logo(cx));
            }
            Setting::Updates => {}
            Setting::AutoUpdates => Settings::update(window, cx, |s| s.updates = defaults.updates),
        }
    }

    fn control(&self, setting: Setting, cx: &App) -> AnyElement {
        let settings = Settings::get(cx);
        match setting {
            Setting::Appearance => {
                let choices = [
                    (Appearance::System, "System"),
                    (Appearance::Light, "Light"),
                    (Appearance::Dark, "Dark"),
                ];
                ButtonGroup::new("appearance")
                    .outline()
                    .small()
                    .w(CHOICES_WIDTH)
                    .children(
                        choices
                            .iter()
                            .map(|(value, name)| choice(name, settings.appearance == *value, cx)),
                    )
                    .on_click(move |clicked, window, cx| {
                        if let Some((value, _)) = clicked.first().and_then(|&i| choices.get(i)) {
                            let value = *value;
                            Settings::update(window, cx, |s| s.appearance = value);
                        }
                    })
                    .into_any_element()
            }
            Setting::TextSize => {
                let size = settings.font_size;
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("smaller")
                            .ghost()
                            .small()
                            .icon(IconName::Minus)
                            .disabled(size <= *FONT_SIZES.start())
                            .on_click(|_, window, cx| {
                                Settings::update(window, cx, |s| s.font_size -= 1)
                            }),
                    )
                    .child(div().w(px(48.)).text_center().child(format!("{size} px")))
                    .child(
                        Button::new("larger")
                            .ghost()
                            .small()
                            .icon(IconName::Plus)
                            .disabled(size >= *FONT_SIZES.end())
                            .on_click(|_, window, cx| {
                                Settings::update(window, cx, |s| s.font_size += 1)
                            }),
                    )
                    .into_any_element()
            }
            Setting::ReduceMotion => {
                let choices = [
                    (ReduceMotion::System, "System"),
                    (ReduceMotion::On, "On"),
                    (ReduceMotion::Off, "Off"),
                ];
                ButtonGroup::new("reduce-motion")
                    .outline()
                    .small()
                    .w(CHOICES_WIDTH)
                    .children(
                        choices.iter().map(|(value, name)| {
                            choice(name, settings.reduce_motion == *value, cx)
                        }),
                    )
                    .on_click(move |clicked, window, cx| {
                        if let Some((value, _)) = clicked.first().and_then(|&i| choices.get(i)) {
                            let value = *value;
                            Settings::update(window, cx, |s| s.reduce_motion = value);
                        }
                    })
                    .into_any_element()
            }
            Setting::TimeFormat => {
                let choices = [
                    (TimeFormat::System, "System"),
                    (TimeFormat::TwelveHour, "12-hour"),
                    (TimeFormat::TwentyFourHour, "24-hour"),
                ];
                ButtonGroup::new("time-format")
                    .outline()
                    .small()
                    .w(CHOICES_WIDTH)
                    .children(
                        choices
                            .iter()
                            .map(|(value, name)| choice(name, settings.time_format == *value, cx)),
                    )
                    .on_click(move |clicked, window, cx| {
                        if let Some((value, _)) = clicked.first().and_then(|&i| choices.get(i)) {
                            let value = *value;
                            log::debug!("time format: {value:?}");
                            Settings::update(window, cx, |s| s.time_format = value);
                        }
                    })
                    .into_any_element()
            }
            Setting::CodeColors => {
                let choices = [(true, "On"), (false, "Off")];
                ButtonGroup::new("code-colors")
                    .outline()
                    .small()
                    .w(CHOICES_WIDTH)
                    .children(
                        choices
                            .iter()
                            .map(|(value, name)| choice(name, settings.code_colors == *value, cx)),
                    )
                    .on_click(move |clicked, window, cx| {
                        if let Some((value, _)) = clicked.first().and_then(|&i| choices.get(i)) {
                            let value = *value;
                            log::debug!("code colors: {}", if value { "on" } else { "off" });
                            Settings::update(window, cx, |s| s.code_colors = value);
                        }
                    })
                    .into_any_element()
            }
            Setting::SendWith => {
                let choices = [
                    (SendWith::Enter, "Enter"),
                    (SendWith::CmdOrCtrlEnter, SEND_KEY),
                ];
                ButtonGroup::new("send-with")
                    .outline()
                    .small()
                    .w(CHOICES_WIDTH)
                    .children(
                        choices
                            .iter()
                            .map(|(value, name)| choice(name, settings.send_with == *value, cx)),
                    )
                    .on_click(move |clicked, window, cx| {
                        if let Some((value, _)) = clicked.first().and_then(|&i| choices.get(i)) {
                            let value = *value;
                            log::debug!("send with: {value:?}");
                            Settings::update(window, cx, |s| s.send_with = value);
                        }
                    })
                    .into_any_element()
            }
            Setting::VimMode => {
                let choices = [(true, "On"), (false, "Off")];
                ButtonGroup::new("vim-mode")
                    .outline()
                    .small()
                    .w(CHOICES_WIDTH)
                    .children(
                        choices
                            .iter()
                            .map(|(value, name)| choice(name, settings.vim_mode == *value, cx)),
                    )
                    .on_click(move |clicked, window, cx| {
                        if let Some((value, _)) = clicked.first().and_then(|&i| choices.get(i)) {
                            let value = *value;
                            log::debug!("vim mode: {}", if value { "on" } else { "off" });
                            Settings::update(window, cx, |s| s.vim_mode = value);
                        }
                    })
                    .into_any_element()
            }
            Setting::ServerLogo => {
                let length = self
                    .workspace
                    .upgrade()
                    .and_then(|workspace| workspace.read(cx).logo_length(cx));
                let now = match length {
                    None => "None".to_string(),
                    Some(length) if length > 0. => format!("Animated, {length} s"),
                    Some(_) => "Still".to_string(),
                };
                let workspace = self.workspace.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(now),
                    )
                    .child(
                        Button::new("choose-logo")
                            .outline()
                            .small()
                            .label("Choose…")
                            .on_click(move |_, window, cx| {
                                _ = workspace.update(cx, |workspace, cx| {
                                    workspace.choose_server_logo(window, cx)
                                });
                            }),
                    )
                    .into_any_element()
            }
            Setting::Closing => {
                let choices = [
                    (Closing::KeepRunning, "Keep running"),
                    (Closing::Quit, "Quit"),
                ];
                ButtonGroup::new("closing")
                    .outline()
                    .small()
                    .w(CHOICES_WIDTH)
                    .children(
                        choices
                            .iter()
                            .map(|(value, name)| choice(name, settings.closing == *value, cx)),
                    )
                    .on_click(move |clicked, window, cx| {
                        if let Some((value, _)) = clicked.first().and_then(|&i| choices.get(i)) {
                            let value = *value;
                            log::debug!("closing the window: {value:?}");
                            Settings::update(window, cx, |s| s.closing = value);
                        }
                    })
                    .into_any_element()
            }
            Setting::Updates => updates_control(cx),
            Setting::AutoUpdates => {
                let choices = [
                    (UpdatesChoice::Notify, "Notify"),
                    (UpdatesChoice::Quiet, "Quiet"),
                    (UpdatesChoice::Off, "Off"),
                ];
                ButtonGroup::new("auto-updates")
                    .outline()
                    .small()
                    .w(CHOICES_WIDTH)
                    .children(
                        choices
                            .iter()
                            .map(|(value, name)| choice(name, settings.updates == *value, cx)),
                    )
                    .on_click(move |clicked, window, cx| {
                        if let Some((value, _)) = clicked.first().and_then(|&i| choices.get(i)) {
                            let value = *value;
                            log::debug!("automatic updates: {value:?}");
                            Settings::update(window, cx, |s| s.updates = value);
                        }
                    })
                    .into_any_element()
            }
        }
    }

    /// Under a row, when something about it went wrong.
    fn problem(&self, setting: Setting, cx: &App) -> Option<String> {
        match setting {
            Setting::ServerLogo => self
                .workspace
                .upgrade()
                .and_then(|workspace| workspace.read(cx).logo_error()),
            Setting::Updates => match Updater::get(cx)?.read(cx).status() {
                Status::Failed(error) => Some(format!("Couldn't update: {error}")),
                _ => None,
            },
            _ => None,
        }
    }

    /// Under a row, muted: something worth knowing about it.
    fn note(&self, setting: Setting, cx: &App) -> Option<String> {
        match setting {
            Setting::Updates => Some(Updater::get(cx)?.read(cx).unavailable()?.explain()),
            _ => None,
        }
    }

    fn row(&self, setting: Setting, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let modified = self.is_modified(setting, cx);
        let reset = cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.reset(setting, window, cx);
            cx.notify();
        });
        let title = div()
            .flex()
            .items_center()
            .gap_1()
            .h(px(24.))
            .child(div().text_sm().font_medium().child(setting.title()))
            .when(modified, |title| {
                title.child(
                    Button::new(SharedString::from(format!("reset-{setting:?}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::RotateCcw)
                        .tooltip("Reset to default")
                        .on_click(reset),
                )
            });
        div()
            .flex()
            .flex_col()
            .py_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_6()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .flex_1()
                            .min_w_0()
                            .max_w(relative(0.66))
                            .child(title)
                            .child(div().text_xs().text_color(theme.muted_foreground).child(
                                match setting {
                                    Setting::Updates => {
                                        format!("{} {}", setting.description(), last_checked(cx))
                                    }
                                    _ => setting.description(),
                                },
                            )),
                    )
                    .child(div().flex_none().child(self.control(setting, cx))),
            )
            .children(self.note(setting, cx).map(|note| {
                div()
                    .pt_1()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(note)
            }))
            .children(self.problem(setting, cx).map(|why| {
                div()
                    .pt_1()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(why)
            }))
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let searching = !self.query.is_empty();
        let shown = self.shown(cx);
        let pages = Page::ALL
            .into_iter()
            // While searching, only the pages with something found.
            .filter(|page| !searching || shown.iter().any(|s| s.page() == *page))
            .map(|page| {
                let selected = !searching && page == self.page;
                div()
                    .id(page.name())
                    .px_2()
                    .py_1()
                    .rounded(crate::workspace::ITEM_RADIUS)
                    .text_sm()
                    .cursor_pointer()
                    .when(selected, |item| {
                        item.bg(theme.sidebar_accent)
                            .text_color(theme.sidebar_accent_foreground)
                    })
                    .when(!selected, |item| {
                        item.text_color(theme.sidebar_foreground)
                            .hover(|item| item.bg(theme.sidebar_accent.opacity(0.5)))
                    })
                    .child(page.name())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        log::debug!("settings window: page {}", page.name());
                        this.page = page;
                        // Picking a page ends a search.
                        this.search
                            .update(cx, |search, cx| search.set_value("", window, cx));
                        this.query.clear();
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .w(px(220.))
            .h_full()
            .flex_none()
            .p_3()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .child(
                div().pb_2().child(
                    Input::new(&self.search).small().cleanable(true).prefix(
                        Icon::new(IconName::Search)
                            .small()
                            .text_color(theme.muted_foreground),
                    ),
                ),
            )
            .children(pages)
            .child(div().flex_1())
            // Below a line, what opens elsewhere: rows like the pages', with
            // the arrow that says so.
            .child(div().h(px(1.)).my_2().bg(theme.sidebar_border))
            // Your account isn't a setting of this machine's: it's on the
            // server, in its own window. Only while logged in.
            .when(self.workspace.upgrade().is_some(), |sidebar| {
                let workspace = self.workspace.clone();
                sidebar.child(
                    link_row("my-account", "My account", cx).on_click(move |_, _, cx| {
                        _ = workspace.update(cx, |workspace, cx| workspace.open_account(cx));
                    }),
                )
            })
            .child(
                link_row("edit-file", "Edit settings.yaml", cx)
                    .on_click(|_, window, cx| settings::edit_file(window, cx)),
            )
            .child(
                action_row("reset", "Reset to defaults", cx)
                    .on_click(|_, window, cx| reset_to_defaults(window, cx)),
            )
    }

    fn content(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let shown = self.shown(cx);
        let problem = settings::problem(cx);
        let heading =
            |text: &'static str| div().pt_4().pb_1().text_lg().font_semibold().child(text);

        let mut content = div()
            .id("settings-page")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .px_8()
            .pb_8()
            .flex()
            .flex_col()
            // The settings file couldn't be read: say why, until it's fixed.
            .children(problem.map(|problem| {
                div()
                    .mt_4()
                    .p_3()
                    .rounded(crate::workspace::ITEM_RADIUS)
                    .border_1()
                    .border_color(theme.danger)
                    .text_sm()
                    .text_color(theme.danger)
                    .child(format!(
                        "settings.yaml can't be used, or changed from here, until it's fixed: {problem}"
                    ))
            }));

        if self.query.is_empty() {
            content = content.child(heading(self.page.name()));
            for setting in shown {
                content = content.child(self.row(setting, cx));
            }
        } else if shown.is_empty() {
            content = content.child(
                div()
                    .pt_8()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("No settings match “{}”.", self.query)),
            );
        } else {
            // The pages in order, each with what was found on it.
            for page in Page::ALL {
                let found: Vec<_> = shown.iter().filter(|s| s.page() == page).collect();
                if found.is_empty() {
                    continue;
                }
                content = content.child(heading(page.name()));
                for setting in found {
                    content = content.child(self.row(*setting, cx));
                }
            }
        }
        content
    }
}

/// A row at the bottom of the sidebar for something that opens elsewhere
/// (another window, a file): lit across its width on hover, as the pages
/// are, with an arrow pointing out.
fn link_row(id: &'static str, label: &'static str, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    action_row(id, label, cx).child(
        Icon::new(IconName::ExternalLink)
            .xsmall()
            .text_color(theme.muted_foreground),
    )
}

/// A row like [`link_row`] for something done here (a dialog): no arrow.
fn action_row(id: &'static str, label: &'static str, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_1()
        .rounded(crate::workspace::ITEM_RADIUS)
        .text_sm()
        .cursor_pointer()
        .text_color(theme.sidebar_foreground)
        .hover(|row| row.bg(theme.sidebar_accent.opacity(0.5)))
        .child(label)
}

/// The Version row's control: what the updater is doing, and a button to
/// look now, or to restart into what it installed.
/// "Last checked: today at 14:05.", from when a look last got an answer.
fn last_checked(cx: &App) -> String {
    let Some(checked) = State::get(cx).updates_checked else {
        return "Last checked: never.".into();
    };
    let checked = checked.to_zoned_datetime(TimeZone::system());
    let today = Timestamp::now()
        .to_zoned_datetime(TimeZone::system())
        .date();
    let day = if checked.date() == today {
        "today".to_owned()
    } else if checked.date().tomorrow().is_ok_and(|next| next == today) {
        "yesterday".to_owned()
    } else {
        checked.strftime("%B %-d").to_string()
    };
    format!(
        "Last checked: {day} at {}.",
        crate::clock::time(&checked, cx)
    )
}

fn updates_control(cx: &App) -> AnyElement {
    let Some(updater) = Updater::get(cx) else {
        return div().into_any_element();
    };
    let updater_ref = updater.read(cx);
    if updater_ref.unavailable().is_some() {
        return div().into_any_element();
    }
    let muted = |text: String| {
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(text)
    };
    let check = {
        let updater = updater.clone();
        move |busy: bool| {
            let updater = updater.clone();
            Button::new("check-updates")
                .outline()
                .small()
                .label("Check now")
                .disabled(busy)
                .on_click(move |_, _, cx| {
                    updater.update(cx, |updater, cx| updater.check(true, cx));
                })
        }
    };
    let (text, button) = match updater_ref.status() {
        Status::Idle | Status::Failed(_) => (None, check(false).into_any_element()),
        Status::UpToDate => (
            Some("Up to date".to_string()),
            check(false).into_any_element(),
        ),
        Status::Checking => (Some("Looking…".into()), check(true).into_any_element()),
        Status::Downloading { version, progress } => (
            Some(format!("Downloading {version}… {:.0}%", progress * 100.)),
            check(true).into_any_element(),
        ),
        Status::Installing { version } => (
            Some(format!("Installing {version}…")),
            check(true).into_any_element(),
        ),
        Status::Ready { version } => (
            Some(format!("{version} is ready")),
            Button::new("restart-to-update")
                .primary()
                .small()
                .label("Restart")
                .on_click(|_, _, cx| updates::restart(cx))
                .into_any_element(),
        ),
    };
    div()
        .flex()
        .items_center()
        .gap_2()
        .children(text.map(muted))
        .child(button)
        .into_any_element()
}

impl Render for SettingsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus)
            // Escape closes it, as a floating window (it floats on tiling
            // compositors) is expected to; caught on its way in, before the
            // search field gets it.
            .capture_key_down(cx.listener(|_, event: &KeyDownEvent, window, _| {
                let key = &event.keystroke;
                if key.key == "escape" && !key.modifiers.modified() {
                    log::debug!("settings window: Escape closes it");
                    window.remove_window();
                }
            }))
            .size_full()
            .font(crate::fonts::ui(cx))
            .flex()
            .overflow_hidden()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.sidebar(cx))
            .child(self.content(cx))
    }
}

/// Reset to defaults: asked first, then every setting back to its default
/// (your file with all of them commented out).
fn reset_to_defaults(window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, |alert, _, _| {
        alert
            .title("Reset to defaults?")
            .description("Every setting goes back to its default.")
            .show_cancel(true)
            .ok_text("Reset")
            .ok_variant(ButtonVariant::Danger)
            .on_ok(|_, window, cx| {
                log::debug!("settings: reset to defaults");
                Settings::update(window, cx, |settings| *settings = Settings::default());
                true
            })
    });
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that brings GPUI's own `test` attribute along.
    use super::{Page, Setting};

    #[test]
    fn every_setting_is_on_a_page_and_found_by_its_title() {
        for setting in Setting::ALL {
            assert!(Page::ALL.contains(&setting.page()));
            assert!(setting.matches(&setting.title().to_lowercase()));
        }
        assert!(Setting::ServerLogo.matches("appearance"));
        assert!(Setting::TextSize.matches("appearance"));
        assert!(!Setting::TextSize.matches("logo"));
        assert!(Setting::Closing.matches("tray") || Setting::Closing.matches("dock"));
    }
}
