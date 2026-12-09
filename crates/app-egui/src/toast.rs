//! Toast rendering and the error → toast rule (ARCHITECTURE §9.1): the title is the
//! translated `code` (or a caller-supplied context title), the backend's English `message` is
//! the detail. Failures are never swallowed.

use ble_core::CoreError;
use eframe::egui;
use worker_ui::toast::{ToastLevel, ToastTexts, Toasts};

use crate::i18n::{error_title, t};
use crate::model::toast::{ToastKind, ToastModel};

/// Error toast, the app's words first and the backend's English `message` last, small and
/// dimmed (TST-1, decision 4-4). Without `title`: title = translated code, detail = message.
/// With `title` (e.g. "Could not start the scan"): hint = translated code, detail = message.
pub fn push_error(toasts: &mut ToastModel, err: &CoreError, title: Option<String>, now: f64) {
    tracing::warn!(code = err.code.as_str(), message = %err.message, context = ?title, "error shown to user");
    let (title, hint) = match title {
        Some(title) => (title, Some(error_title(err))),
        None => (error_title(err), None),
    };
    toasts.push_with_hint(
        ToastKind::Error,
        title,
        hint,
        Some(err.message.clone()),
        now,
    );
}

/// Moves the toasts queued in `inbox` (the model's queue, filled by the screens) to `stack`
/// (`worker_ui::toast::Toasts`, TST-2) and draws the stack bottom-right, `bottom_inset` above the
/// window's bottom edge (the status bar). The stack runs the timers (4 s, errors 8 s), pauses
/// them while the pointer is over a toast, and schedules the repaint that expires them.
pub fn show(ctx: &egui::Context, inbox: &mut ToastModel, stack: &mut Toasts, bottom_inset: f32) {
    let now = ctx.input(|i| i.time);
    // Drops what already ran out in the queue itself (nothing waits there for long).
    inbox.expire(now);
    for toast in inbox.toasts().to_vec() {
        let level = match toast.kind {
            ToastKind::Info => ToastLevel::Info,
            ToastKind::Success => ToastLevel::Success,
            ToastKind::Warn => ToastLevel::Warning,
            ToastKind::Error => ToastLevel::Error,
        };
        match toast.hint {
            Some(hint) => stack.push_with_hint(level, toast.title, Some(hint), toast.detail),
            None => stack.push(level, toast.title, toast.detail, None),
        }
        inbox.dismiss(toast.id);
    }
    let dismiss = t("common.dismiss");
    let open_folder = t("settings.openDataFolder");
    let texts = ToastTexts {
        open_folder: &open_folder,
        dismiss: &dismiss,
    };
    stack.show(ctx, &texts, bottom_inset, &[]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::test_util::{assert_crate_text_sizes, test_ctx};
    use worker_ui::test_support::run_frame;

    /// TST-2: what the screens queue moves to the crate's stack (the queue is empty after a
    /// frame), the stack sits above the status bar, and its text is in the crate's sizes.
    #[test]
    fn queued_toasts_move_to_the_stack_above_the_status_bar() {
        let ctx = test_ctx();
        let mut inbox = ToastModel::default();
        let mut stack = Toasts::new();
        push_error(&mut inbox, &CoreError::internal("write failed"), None, 0.0);
        inbox.push(ToastKind::Success, "Saved".to_owned(), None, 0.0);
        let bar = 24.0;
        let mut out = None;
        for _ in 0..3 {
            out = Some(run_frame(&ctx, |ui| {
                show(ui.ctx(), &mut inbox, &mut stack, bar)
            }));
        }
        assert!(inbox.toasts().is_empty());
        assert_eq!(stack.len(), 2);
        let rect = egui::AreaState::load(&ctx, worker_ui::toast::area_id())
            .expect("the stack was drawn")
            .rect();
        assert!(
            rect.bottom() <= ctx.content_rect().bottom() - bar + 0.5,
            "{rect:?}"
        );
        assert!(rect.right() <= ctx.content_rect().right(), "{rect:?}");
        assert_crate_text_sizes(&out.unwrap(), "toasts");
    }
}
