use std::borrow::Cow;
use std::sync::{Arc, Weak};

use proteus_extension::{Value, ui};
use ui::Node as _;

use super::model::{Status, Step};

/// Mounted current-turn popups own their immutable tree. A badge, settings
/// page, or this cache alone cannot keep it alive after the last popup closes.
#[derive(Default)]
pub(super) struct CurrentPopup {
    key: (u64, bool),
    root: Weak<Value>,
}

impl CurrentPopup {
    pub(super) fn root(
        &mut self,
        epoch: u64,
        running: bool,
        build: impl FnOnce() -> Value,
    ) -> Arc<Value> {
        let key = (epoch, running);
        if self.key == key
            && let Some(root) = self.root.upgrade()
        {
            return root;
        }
        let root = Arc::new(build());
        self.key = key;
        self.root = Arc::downgrade(&root);
        root
    }
}

/// Real details and the opt-in settings example share every rendering rule.
pub fn details<'a>(steps: impl IntoIterator<Item = impl Into<Step<'a>>>) -> Value {
    ui::stack(
        steps
            .into_iter()
            .map(|step| {
                let Step { text, status } = step.into();
                let label = if text.trim().is_empty() {
                    Cow::Borrowed("Шаг без описания")
                } else {
                    text
                };
                let (icon, tone) = match status {
                    Status::Completed => ("circle-check", "success"),
                    Status::InProgress => ("circle-dot", "warning"),
                    Status::Pending => ("minus", "muted"),
                    Status::Unknown => ("triangle-alert", "warning"),
                };
                let mut content = vec![
                    ui::icon(icon).with("tone", tone),
                    ui::text("")
                        .with("text", Value::String(label.into_owned()))
                        .with(
                            "tone",
                            if status == Status::Completed {
                                "muted"
                            } else {
                                "default"
                            },
                        ),
                ];
                if status == Status::Unknown {
                    content.push(ui::muted("Статус неизвестен"));
                }
                ui::bar(content).with("border", false)
            })
            .collect(),
    )
    .with("gap", "none")
}

pub const DEMO: &[Step<'static>] = &[
    Step {
        text: Cow::Borrowed("Изучить задачу"),
        status: Status::Completed,
    },
    Step {
        text: Cow::Borrowed("Подготовить изменения"),
        status: Status::InProgress,
    },
    Step {
        text: Cow::Borrowed("Проверить результат"),
        status: Status::Pending,
    },
];

#[cfg(test)]
#[test]
fn owned_and_borrowed_rows_match_without_copying_owned_text() {
    let step = Step {
        text: Cow::Owned("Проверить итог 🧪\r\n".repeat(128)),
        status: Status::InProgress,
    };
    let borrowed = details([&step]);
    let original = step.text.as_ptr();
    let owned = details([step]);
    assert_eq!(borrowed.to_string(), owned.to_string());
    let text = owned["children"][0]["children"][1]["text"]
        .as_str()
        .unwrap();
    assert_eq!(text.as_ptr(), original);
}

#[cfg(test)]
#[test]
fn current_popups_share_only_mounted_roots_for_the_same_projection() {
    let mut cache = CurrentPopup::default();
    let first = cache.root(1, true, || ui::text("running"));
    let sibling = cache.root(1, true, || unreachable!());
    assert!(Arc::ptr_eq(&first, &sibling));
    let later = cache.root(1, false, || ui::text("settled"));
    assert!(!Arc::ptr_eq(&first, &later));
    let fresh = cache.root(2, false, || ui::text("next entry"));
    assert_ne!(later, fresh);
    let last = Arc::downgrade(&fresh);
    drop(fresh);
    assert!(last.upgrade().is_none());
    assert_eq!(
        cache.root(2, false, || ui::text("rebuilt")).as_ref(),
        &ui::text("rebuilt")
    );
}
