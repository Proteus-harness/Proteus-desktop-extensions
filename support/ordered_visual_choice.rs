//! Ordered visual settings shared by the shipped usage and TPS panels.
use proteus_extension::ui::{select_owned, setting_row};
use proteus_extension::{Preferences, Value, json};

// A setting owns the wire key, the options offered to the user, and
// their typed meanings. The first row is both the fallback and reset choice.
pub(crate) type Choice<T> = (&'static str, &'static str, T);

pub(crate) struct Setting<T: 'static> {
    pub(crate) key: &'static str,
    pub(crate) row: &'static str,
    pub(crate) title: &'static str,
    pub(crate) choices: &'static [Choice<T>],
}

impl<T: Copy> Setting<T> {
    fn index(&self, value: &Value) -> Option<usize> {
        let id = value.as_str()?;
        self.choices.iter().position(|&(key, _, _)| key == id)
    }

    pub(crate) fn selected(&self, preferences: &Preferences) -> Choice<T> {
        let index = preferences
            .get(self.key)
            .and_then(|value| self.index(value))
            .unwrap_or(0);
        self.choices[index]
    }

    pub(crate) fn row(&self, (value, label, _): Choice<T>) -> Value {
        let options = self
            .choices
            .iter()
            .map(|&(id, label, _)| (json!(id), label.into()));
        setting_row(
            self.row,
            self.title,
            select_owned(self.key, label, options, &json!(value), self.key),
        )
    }

    /// Unknown action/value is None; a selected default is Some(None).
    pub(crate) fn edit(&self, key: &str, value: &Value) -> Option<Option<Value>> {
        if key != self.key {
            return None;
        }
        let index = self.index(value)?;
        Some((index != 0).then(|| value.clone()))
    }
}
