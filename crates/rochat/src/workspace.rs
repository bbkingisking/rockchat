//! The signed-in part of the app. For now: who you are, and a way to log out.
//! The room list and messages will live here.

use gpui_kit::component::ActiveTheme;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::*;
use rocketchat_api::Session;
use rocketchat_api::user::User;

use crate::saved_session::SavedSession;
use crate::tokio_bridge;

/// Emitted once the user has logged out; the workspace is done.
pub struct LoggedOut {
    /// Something that went wrong while logging out, worth telling the user.
    pub notice: Option<SharedString>,
}

impl EventEmitter<LoggedOut> for Workspace {}

pub struct Workspace {
    session: Session,
    user: User,
    /// A message for the user, e.g. from logging in.
    notice: Option<SharedString>,
    /// Logging out is in progress.
    busy: bool,
    _request: Option<Task<()>>,
}

impl Workspace {
    pub fn new(session: Session, user: User, notice: Option<SharedString>) -> Self {
        Self {
            session,
            user,
            notice,
            busy: false,
            _request: None,
        }
    }

    /// Logs out on the server and forgets the saved session, then emits [`LoggedOut`].
    fn log_out(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();

        let session = self.session.clone();
        self._request = Some(cx.spawn(async move |this, cx| {
            let on_server = tokio_bridge::run(async move { session.logout().await }).await;
            let on_device = cx.background_spawn(async { SavedSession::delete() }).await;

            // Log out here even if something failed; just say what.
            let notice = match (on_server, on_device) {
                (Err(error), _) => Some(format!("Couldn't log out on the server: {error}")),
                (_, Err(error)) => Some(format!("Couldn't remove the saved login: {error}")),
                _ => None,
            };
            _ = this.update(cx, |_, cx| {
                cx.emit(LoggedOut {
                    notice: notice.map(Into::into),
                });
            });
        }));
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(360.))
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(Label::new(format!("Logged in as @{}", self.user.username)))
                    .child(
                        Button::new("log-out")
                            .ghost()
                            .label("Log out")
                            .loading(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.log_out(cx))),
                    ),
            )
            .children(self.notice.clone().map(|notice| {
                div()
                    .text_color(cx.theme().danger)
                    .child(Label::new(notice))
            }))
    }
}
