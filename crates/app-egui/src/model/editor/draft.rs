//! Editor draft with dirty tracking. The editor edits [`Draft::draft_mut`]
//! directly until the user saves or reverts; callers confirm before loading another item while
//! [`Draft::dirty`].

/// `canon` maps an item to its canonical form; equivalent edits (a cleared optional field)
/// compare equal there, so they are not "dirty".
#[derive(Debug, Clone)]
pub struct Draft<T> {
    base: Option<T>,
    draft: Option<T>,
    canon: fn(&T) -> T,
}

impl<T: Clone + PartialEq> Draft<T> {
    pub fn new(canon: fn(&T) -> T) -> Draft<T> {
        Draft {
            base: None,
            draft: None,
            canon,
        }
    }

    /// Nothing loaded.
    pub fn is_empty(&self) -> bool {
        self.draft.is_none()
    }

    /// The value being edited.
    pub fn draft(&self) -> Option<&T> {
        self.draft.as_ref()
    }

    pub fn draft_mut(&mut self) -> Option<&mut T> {
        self.draft.as_mut()
    }

    /// The last saved / loaded version.
    #[allow(dead_code, reason = "part of the shared editor API (Peripheral tab)")]
    pub fn base(&self) -> Option<&T> {
        self.base.as_ref()
    }

    pub fn dirty(&self) -> bool {
        match (&self.draft, &self.base) {
            (Some(d), Some(b)) => (self.canon)(d) != (self.canon)(b),
            _ => false,
        }
    }

    /// Loads an item as both base and draft (discards edits; callers confirm first when dirty).
    pub fn load(&mut self, item: Option<T>) {
        self.draft = item.clone();
        self.base = item;
    }

    /// Edits the draft; no-op when nothing is loaded.
    #[allow(dead_code, reason = "part of the shared editor API (Peripheral tab)")]
    pub fn update(&mut self, f: impl FnOnce(&mut T)) {
        if let Some(d) = &mut self.draft {
            f(d);
        }
    }

    /// Marks `saved` as the new base (and draft).
    pub fn commit(&mut self, saved: T) {
        self.draft = Some(saved.clone());
        self.base = Some(saved);
    }

    pub fn revert(&mut self) {
        self.draft = self.base.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, PartialEq, Debug)]
    struct Item {
        name: String,
        note: Option<String>,
    }

    /// An empty optional field is the same as an unset one.
    fn canon(i: &Item) -> Item {
        Item {
            name: i.name.trim().to_owned(),
            note: i.note.clone().filter(|n| !n.trim().is_empty()),
        }
    }

    fn item(name: &str) -> Item {
        Item {
            name: name.into(),
            note: None,
        }
    }

    #[test]
    fn dirty_follows_canonical_form() {
        let mut d = Draft::new(canon);
        assert!(d.is_empty() && !d.dirty());
        d.load(Some(item("a")));
        assert!(!d.dirty());
        d.update(|i| i.name = "b".into());
        assert!(d.dirty());
        d.revert();
        assert!(!d.dirty());
        assert_eq!(d.draft(), Some(&item("a")));
        // Equivalent edits are not dirty.
        d.update(|i| {
            i.name = " a ".into();
            i.note = Some("  ".into());
        });
        assert!(!d.dirty());
    }

    #[test]
    fn commit_and_load_replace_both() {
        let mut d = Draft::new(canon);
        d.load(Some(item("a")));
        d.update(|i| i.name = "b".into());
        d.commit(item("b"));
        assert!(!d.dirty());
        assert_eq!(d.base(), Some(&item("b")));
        d.load(None);
        assert!(d.is_empty() && d.base().is_none());
        d.update(|i| i.name = "x".into()); // no-op without a draft
        assert!(d.draft().is_none());
    }
}
