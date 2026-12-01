//! Validation issues shared by the editors: pure validation functions
//! return issues addressed by a dotted `path` (`"services.0.characteristics.1.uuid"`); the UI
//! shows them inline and blocks saving on errors. `code` is translated by the owning feature
//! (`<area>.issue.<code>`).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warn,
}

impl Severity {
    #[cfg(test)]
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warn => "warn",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub path: String,
    pub code: String,
    pub severity: Severity,
    /// `{name}` placeholders of the message.
    pub params: Vec<(String, String)>,
}

impl Issue {
    pub fn new(path: impl Into<String>, code: impl Into<String>, severity: Severity) -> Issue {
        Issue {
            path: path.into(),
            code: code.into(),
            severity,
            params: Vec::new(),
        }
    }

    pub fn error(path: impl Into<String>, code: impl Into<String>) -> Issue {
        Issue::new(path, code, Severity::Error)
    }

    pub fn warn(path: impl Into<String>, code: impl Into<String>) -> Issue {
        Issue::new(path, code, Severity::Warn)
    }

    pub fn with_param(mut self, name: &str, value: impl ToString) -> Issue {
        self.params.push((name.to_owned(), value.to_string()));
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }

    /// `"error:steps.0.value:hexOdd"` — compact form used by tests.
    #[cfg(test)]
    pub fn summary(&self) -> String {
        format!("{}:{}:{}", self.severity.as_str(), self.path, self.code)
    }

    /// Localized message: `t("<prefix>.<code>")` with this issue's parameters.
    pub fn describe(&self, key_prefix: &str) -> String {
        let params: Vec<(&str, &str)> = self
            .params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        crate::i18n::t_with(&format!("{key_prefix}.{}", self.code), &params)
    }
}

pub fn has_errors(issues: &[Issue]) -> bool {
    issues.iter().any(Issue::is_error)
}

pub fn error_count(issues: &[Issue]) -> usize {
    issues.iter().filter(|i| i.is_error()).count()
}

/// Issues addressed exactly at `path`.
pub fn issues_at<'a>(issues: &'a [Issue], path: &str) -> Vec<&'a Issue> {
    issues.iter().filter(|i| i.path == path).collect()
}

/// Issues at `path` or below it (`"steps.2"` matches `"steps.2.value"`).
pub fn issues_under<'a>(issues: &'a [Issue], path: &str) -> Vec<&'a Issue> {
    issues
        .iter()
        .filter(|i| {
            i.path == path
                || i.path
                    .strip_prefix(path)
                    .is_some_and(|rest| rest.starts_with('.'))
        })
        .collect()
}

/// Worst severity among the issues, `None` when there are none.
pub fn worst_severity<'a>(issues: impl IntoIterator<Item = &'a Issue>) -> Option<Severity> {
    let mut worst = None;
    for i in issues {
        if i.is_error() {
            return Some(Severity::Error);
        }
        worst = Some(Severity::Warn);
    }
    worst
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_queries() {
        let list = vec![
            Issue::error("steps.2.value", "hexOdd"),
            Issue::warn("steps.2", "x"),
            Issue::error("steps.20.value", "y"),
            Issue::warn("name", "z").with_param("n", 3),
        ];
        assert_eq!(issues_at(&list, "steps.2").len(), 1);
        // "steps.2" must not match "steps.20.…"
        assert_eq!(issues_under(&list, "steps.2").len(), 2);
        assert!(has_errors(&list));
        assert_eq!(error_count(&list), 2);
        assert_eq!(worst_severity(&list[3..]), Some(Severity::Warn));
        assert_eq!(worst_severity(&list), Some(Severity::Error));
        assert_eq!(worst_severity(&list[..0]), None);
        assert_eq!(list[0].summary(), "error:steps.2.value:hexOdd");
        assert_eq!(list[3].params, vec![("n".to_owned(), "3".to_owned())]);
    }
}
