//! Toast queue. Time is passed in (seconds, egui's
//! `input.time`) so the model stays pure.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "info/success toasts come with the stage-2 screens"
    )
)]
pub enum ToastKind {
    Info,
    Success,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Toast {
    pub id: u64,
    pub kind: ToastKind,
    pub title: String,
    /// What it means in the app's words, under the title (an error's translated code).
    pub hint: Option<String>,
    /// The backend's or OS's own words, small and dimmed (TST-1, decision 4-4).
    pub detail: Option<String>,
    /// When it disappears (seconds, same clock as `now`); `None` = sticky.
    pub expires_at: Option<f64>,
}

pub const MAX_TOASTS: usize = 5;
pub const ERROR_TIMEOUT_S: f64 = 8.0;
pub const DEFAULT_TIMEOUT_S: f64 = 4.0;

#[derive(Debug, Default)]
pub struct ToastModel {
    toasts: Vec<Toast>,
    next_id: u64,
}

impl ToastModel {
    pub fn toasts(&self) -> &[Toast] {
        &self.toasts
    }

    /// Adds a toast with the default timeout for its kind (errors 8 s, others 4 s).
    pub fn push(
        &mut self,
        kind: ToastKind,
        title: String,
        detail: Option<String>,
        now: f64,
    ) -> u64 {
        let timeout = if kind == ToastKind::Error {
            ERROR_TIMEOUT_S
        } else {
            DEFAULT_TIMEOUT_S
        };
        self.push_with_timeout(kind, title, detail, now, Some(timeout))
    }

    /// `timeout = None` → sticky until dismissed.
    pub fn push_with_timeout(
        &mut self,
        kind: ToastKind,
        title: String,
        detail: Option<String>,
        now: f64,
        timeout: Option<f64>,
    ) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.toasts.push(Toast {
            id,
            kind,
            title,
            hint: None,
            detail: detail.filter(|d| !d.is_empty()),
            expires_at: timeout.map(|t| now + t),
        });
        if self.toasts.len() > MAX_TOASTS {
            let excess = self.toasts.len() - MAX_TOASTS;
            self.toasts.drain(..excess);
        }
        id
    }

    /// [`ToastModel::push`] with a hint line between the title and the detail.
    pub fn push_with_hint(
        &mut self,
        kind: ToastKind,
        title: String,
        hint: Option<String>,
        detail: Option<String>,
        now: f64,
    ) -> u64 {
        let id = self.push(kind, title, detail, now);
        if let Some(t) = self.toasts.iter_mut().find(|t| t.id == id) {
            t.hint = hint.filter(|h| !h.is_empty());
        }
        id
    }

    pub fn dismiss(&mut self, id: u64) {
        self.toasts.retain(|t| t.id != id);
    }

    /// Drops expired toasts; returns the seconds until the next one expires (for
    /// `request_repaint_after`), `None` if nothing is pending.
    pub fn expire(&mut self, now: f64) -> Option<f64> {
        self.toasts
            .retain(|t| t.expires_at.is_none_or(|at| at > now));
        self.toasts
            .iter()
            .filter_map(|t| t.expires_at)
            .map(|at| at - now)
            .reduce(f64::min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_caps_and_expires() {
        let mut m = ToastModel::default();
        for i in 0..7 {
            m.push(ToastKind::Info, format!("t{i}"), None, 0.0);
        }
        assert_eq!(m.toasts().len(), MAX_TOASTS);
        assert_eq!(m.toasts()[0].title, "t2"); // oldest dropped first

        let mut m = ToastModel::default();
        m.push(ToastKind::Info, "info".into(), Some(String::new()), 0.0);
        let err = m.push(ToastKind::Error, "err".into(), Some("detail".into()), 1.0);
        assert_eq!(m.toasts()[0].detail, None, "empty detail is dropped");
        assert_eq!(m.expire(2.0), Some(2.0)); // info expires at 4.0
        assert_eq!(m.expire(4.0), Some(5.0)); // info gone; error at 9.0
        assert_eq!(m.toasts().len(), 1);
        assert_eq!(m.toasts()[0].id, err);
        assert_eq!(m.expire(9.0), None);
        assert!(m.toasts().is_empty());
    }

    #[test]
    fn sticky_and_dismiss() {
        let mut m = ToastModel::default();
        let a = m.push_with_timeout(ToastKind::Warn, "a".into(), None, 0.0, None);
        let b = m.push(ToastKind::Success, "b".into(), None, 0.0);
        assert_eq!(m.expire(100.0), None);
        assert_eq!(m.toasts().len(), 1);
        assert_eq!(m.toasts()[0].id, a);
        assert_ne!(a, b);
        m.dismiss(a);
        assert!(m.toasts().is_empty());
    }
}
