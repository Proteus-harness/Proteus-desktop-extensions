//! Working-tree diff pages. Keep the collected prefix through deferred GETs:
//! SDK responses can expire long before a busy repository finishes loading.
use crate::{
    Git,
    cache::{WorkingDiff, encoded_bytes},
    widgets::{diff_info, file_header, icon_button},
};
use proteus_extension::ui::{Node, button, diff_owned, muted, note, row, spacer, text};
use proteus_extension::{Host, HttpPending, Result, Value, ValueExt, json};
use std::{rc::Rc, sync::Arc};

const FILES: usize = 40;
const BYTES: usize = 4 * 1024 * 1024;
const PREFETCH: usize = 4;
const INCOMPLETE: &str = "Список изменений неполный.";

// Reserve the same framing and escaped header for loading and ready rows.
fn fit_header(left: usize, header: impl FnOnce() -> Value) -> Option<(Value, usize)> {
    let left = left.checked_sub(32)?;
    let info = header();
    let bytes = encoded_bytes(&info, left)?;
    Some((info, left - bytes))
}

struct Part {
    diff: Rc<WorkingDiff>,
    // Budget after this prefix. Truncation restores it without a recount.
    remaining: usize,
}

/// Only the displayed page owns patches. Back history is a list of offsets,
/// since byte-limited pages can have different lengths.
#[derive(Default)]
pub(super) struct Page {
    start: usize,
    back: Vec<usize>,
    next: Option<usize>,
    parts: Vec<Part>,
    limited: bool,
    published_prefix: Option<usize>,
}

impl Page {
    pub(super) fn navigate(&mut self, value: &Value) {
        // An action posted before the last navigation must not skip a page.
        if value.get(0).and_then(Value::as_u64) != Some(self.start as u64) {
            return;
        }
        let Some(next) = value
            .get(1)
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
        else {
            return;
        };
        if self.next == Some(next) {
            self.back.push(self.start);
        } else if self.back.last() == Some(&next) {
            self.back.pop();
        } else {
            return;
        }
        *self = Self {
            start: next,
            back: std::mem::take(&mut self.back),
            ..Default::default()
        };
    }

    pub(super) fn refresh(&mut self) {
        self.published_prefix = None;
        self.parts.clear();
        self.limited = false;
        self.next = None;
    }

    pub(super) fn revalidate(&mut self, entries: &[Value]) {
        self.published_prefix = None;
        // Called only for identical ordered paths. Match per-file revisions,
        // never change counts. A missing token certifies no future snapshot.
        let matched = self
            .parts
            .iter()
            .zip(entries.iter().skip(self.start))
            .take_while(|(part, entry)| {
                part.diff
                    .data()
                    .opt_str("revision")
                    .is_some_and(|revision| entry.opt_str("revision") == Some(revision))
            })
            .count();
        if matched < self.parts.len() || self.limited {
            self.parts.truncate(matched);
            self.limited = false;
            self.next = None;
        }
    }

    fn boundary(&self, total: usize) -> usize {
        (self.start + FILES).min(total)
    }

    fn remaining(&self) -> usize {
        self.parts.last().map_or(BYTES, |part| part.remaining)
    }

    fn load(
        &mut self,
        entries: &[Value],
        mut request: impl FnMut(&str, Option<&str>) -> Result<Rc<WorkingDiff>>,
    ) -> bool {
        let limit = self.boundary(entries.len());
        while !self.limited && self.start + self.parts.len() < limit {
            let at = self.start + self.parts.len();
            let entry = &entries[at];
            let diff = match request(entry.str("path"), entry.opt_str("revision")) {
                Ok(diff) => diff,
                Err(err) if err.is::<HttpPending>() => {
                    // Subscribe to at most one SDK batch. Publish completed
                    // files in source order, independently of arrival order.
                    for later in &entries[at + 1..limit.min(at + PREFETCH)] {
                        let _ = request(later.str("path"), later.opt_str("revision"));
                    }
                    return false;
                }
                // A failed path must not replace the document and navigation.
                // Without a revision this part is retried on the next refresh.
                Err(_) => {
                    WorkingDiff::shared(json!({"path":entry.str("path"),"kind":"unavailable"}))
                }
            };
            let header = || diff_info(diff.data(), Some(entry));
            let remaining = fit_header(self.remaining(), header)
                .and_then(|(_, left)| Some(left - diff.encoded_patch_bytes(left)?));
            let Some(remaining) = remaining else {
                // A single patch can exceed the escaped wire budget. Leave
                // an explicit note and preserve access to the following files.
                self.limited = true;
                break;
            };
            self.parts.push(Part { diff, remaining });
        }
        let end = self.start + self.parts.len().max(1);
        self.next = (end < entries.len()).then_some(end);
        true
    }

    fn controls(&self, total: usize, ready: bool) -> Vec<Value> {
        let end = self.start + self.parts.len();
        let mut items = vec![];
        if let Some(&previous) = self.back.last() {
            items.push(icon_button(
                "chevron-left",
                "changes_page",
                json!([self.start, previous]),
                "Предыдущие файлы",
            ));
        }
        let label = if !ready {
            format!(
                "Загружено {} из {}",
                self.parts.len(),
                self.boundary(total) - self.start
            )
        } else if self.parts.is_empty() {
            format!("Файл {} из {total} превышает предел объёма", self.start + 1)
        } else if self.limited {
            format!("Файлы {}–{end} из {total} · предел объёма", self.start + 1)
        } else {
            format!("Файлы {}–{end} из {total}", self.start + 1)
        };
        items.push(note(label));
        if let Some(next) = self.next {
            items.push(icon_button(
                "chevron-right",
                "changes_page",
                json!([self.start, next]),
                "Следующие файлы",
            ));
        }
        items
    }

    fn content(&self, entries: &[Value], ready: bool) -> Value {
        let mut files = Vec::with_capacity(self.parts.len());
        let mut patch = String::with_capacity(
            self.parts
                .iter()
                .map(|part| part.diff.data().str("patch").len() + 1)
                .sum(),
        );
        for (entry, part) in entries[self.start..].iter().zip(&self.parts) {
            files.push(diff_info(part.diff.data(), Some(entry)));
            if let Some(source) = part.diff.data().opt_str("patch") {
                patch.push_str(source);
                if !patch.ends_with('\n') {
                    patch.push('\n');
                }
            }
        }
        if !ready {
            // File headers are useful before the text arrives. The same IDs
            // and paths survive subsequent redraws, including folded cards.
            let mut left = self.remaining();
            for entry in &entries[self.start + self.parts.len()..self.boundary(entries.len())] {
                let loading = || file_header(entry.str("path"), entry, Some("Загрузка…"));
                let Some((info, remaining)) = fit_header(left, loading) else {
                    break;
                };
                left = remaining;
                files.push(info);
            }
        }
        // A page change gets a fresh viewport, progressive reads within
        // the same page preserve the existing one.
        diff_owned(&format!("changes-{}", self.start), patch).with("files", files)
    }
}

impl Git {
    pub(super) fn changes_document(&mut self, host: &Host, view: &str) -> Result<Vec<Value>> {
        let changes = Arc::clone(&self.changes);
        let entries = changes.list("entries");
        let truncated = changes.bool("truncated");
        let (added, deleted) = (
            changes.i64("added").unwrap_or(0),
            changes.i64("deleted").unwrap_or(0),
        );
        let count = if truncated {
            "Загружено изменений"
        } else {
            "Изменения"
        };
        let lines = if truncated {
            format!("По загруженным: +{added} −{deleted}")
        } else {
            format!("+{added} −{deleted}")
        };
        let header = |mut label: Vec<Value>, retry: bool| {
            label.push(note(lines));
            if retry {
                label.push(spacer());
                label.push(button("Повторить", "diff_all").with("icon", "refresh-cw"));
            }
            row(label)
        };
        if entries.is_empty() {
            self.change_pages.remove(view);
            return Ok(vec![
                header(vec![text(format!("{count}: 0"))], false),
                muted(if truncated {
                    INCOMPLETE
                } else {
                    "Нет изменений для коммита"
                }),
            ]);
        }
        let page = self.change_pages.entry(view.to_owned()).or_default();
        if page.start >= entries.len() {
            *page = Page::default();
        }
        let ready = page.load(entries, |path, revision| {
            self.diffs.read_patch(host, path, revision)
        });
        // Keep SDK wake subscriptions up to date, but avoid serializing the
        // same multi-megabyte document on every poll during a slow GET.
        if !ready
            && host.is_poll_render()
            && host.is_shown(view)
            && self.error.is_none()
            && page.published_prefix == Some(page.parts.len())
        {
            return Err(HttpPending.into());
        }
        page.published_prefix = (!ready && self.error.is_none()).then_some(page.parts.len());
        let label = if !ready || page.start != 0 || page.next.is_some() || page.limited {
            page.controls(entries.len(), ready)
        } else {
            vec![text(format!("{count}: {}", entries.len()))]
        };
        let retry = ready
            && page
                .parts
                .iter()
                .any(|part| part.diff.data().str("kind") == "unavailable");
        let mut children = vec![header(label, retry)];
        if truncated {
            children.push(note(INCOMPLETE));
        }
        if page.parts.is_empty() && page.limited {
            children.push(muted(entries[page.start].str("path")));
        } else {
            children.push(page.content(entries, ready));
        }
        Ok(children)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(count: usize) -> Vec<Value> {
        (0..count)
            .map(|n| json!({"path":format!("{n}.txt"),"status":"modified","revision":"r1"}))
            .collect()
    }

    fn patch(path: &str, _: Option<&str>) -> Result<Rc<WorkingDiff>> {
        Ok(WorkingDiff::shared(
            json!({"path":path,"kind":"text","revision":"r1","patch":format!("+{path}\n")}),
        ))
    }

    #[test]
    fn delayed_reads_keep_the_already_loaded_prefix_beyond_the_sixteen_entry_cache() {
        let entries = entries(18);
        let mut page = Page::default();
        let mut calls = Vec::new();
        // No SDK cache survives from one pass to the next in this fixture.
        assert!(!page.load(&entries, |path, revision| {
            assert_eq!(revision, Some("r1"));
            calls.push(path.to_owned());
            Err(HttpPending.into())
        }));
        assert_eq!(calls, ["0.txt", "1.txt", "2.txt", "3.txt"]);
        let waiting = page.content(&entries, false);
        assert_eq!(waiting.list("files").len(), 18);
        assert_eq!(waiting["files"][17]["path"], "17.txt");
        for boundary in [16, 17, 18] {
            let mut read = Vec::new();
            let ready = page.load(&entries, |path, revision| {
                let n = path.trim_end_matches(".txt").parse::<usize>().unwrap();
                if n >= boundary {
                    return Err(HttpPending.into());
                }
                read.push(n);
                patch(path, revision)
            });
            assert_eq!(ready, boundary == 18);
            if boundary > 16 {
                assert_eq!(read, [boundary - 1]);
            }
            page.revalidate(&entries);
            assert_eq!(page.parts.len(), boundary);
        }
        let ready = page.content(&entries, true);
        assert_eq!(ready["files"][17]["path"], "17.txt");
        assert!(ready.str("patch").ends_with("+16.txt\n+17.txt\n"));
        assert!(page.next.is_none());
    }

    #[test]
    fn failed_patch_keeps_its_place_and_the_rest_of_the_page_and_navigation() {
        let files = entries(85);
        let mut page = Page::default();
        assert!(page.load(&files, patch));
        page.navigate(&json!([0, 40]));
        assert!(page.load(&files, |path, revision| {
            if path == "46.txt" {
                return Err(std::io::Error::other("fixture").into());
            }
            patch(path, revision)
        }));
        let doc = page.content(&files, true);
        assert_eq!(doc["files"][6]["message"], "Diff недоступен");
        assert_eq!(doc["files"][7]["path"], "47.txt");
        assert_eq!(page.next, Some(80));
        assert_eq!(page.back, [0]);
        page.revalidate(&files);
        assert_eq!(page.parts.len(), 6);
        assert!(page.load(&files, patch));
        assert!(page.content(&files, true).str("patch").contains("+46.txt"));
    }

    #[test]
    fn only_an_unavailable_patch_offers_retry_until_the_next_successful_poll() {
        let mut git = Git::default();
        let host = Host::default();
        let empty = git.changes_document(&host, "doc").unwrap();
        assert_eq!(empty[0].list("children").len(), 2);
        let files = entries(2);
        let status = json!({"entries":files, "added":2, "deleted":1});
        git.update(status.clone());
        let page = git.change_pages.entry("doc".to_owned()).or_default();
        assert!(page.load(&files, |path, revision| {
            if path == "1.txt" {
                return Err(std::io::Error::other("fixture").into());
            }
            patch(path, revision)
        }));
        let failure = git.changes_document(&host, "doc").unwrap();
        let action = failure[0].list("children").last().unwrap();
        assert_eq!(action["action"], "diff_all");
        assert_eq!(action["label"], "Повторить");
        assert_eq!(failure[1]["files"][1]["message"], "Diff недоступен");

        // The next status poll keeps the first patch's source token and
        // retries the missing file even when paths and counts did not change.
        git.update(status);
        assert_eq!(git.change_pages["doc"].parts.len(), 1);
        git.diffs
            .insert("1.txt".to_owned(), patch("1.txt", Some("r1")).unwrap());
        let success = git.changes_document(&host, "doc").unwrap();
        let header = success[0].list("children");
        assert_eq!(header.len(), 2);
        assert_eq!(header[0]["text"], "Изменения: 2");
        assert_eq!(header[1]["text"], "+2 −1");
        assert_eq!(header[1]["tone"], "muted");
        assert_eq!(success[1]["patch"], "+0.txt\n+1.txt\n");
    }

    #[test]
    fn page_actions_cannot_skip_files_or_replay_against_another_page() {
        let entries = entries(85);
        let mut page = Page::default();
        for (start, end) in [(0, 40), (40, 80), (80, 85)] {
            assert!(page.load(&entries, patch));
            assert_eq!(page.start, start);
            assert_eq!(page.parts.len(), end - start);
            let shown = page.content(&entries, true);
            assert_eq!(shown["files"][0]["path"], format!("{start}.txt"));
            if end != entries.len() {
                let next = json!([start, end]);
                page.navigate(&json!([start, end + 2]));
                assert_eq!(page.start, start);
                page.navigate(&next);
                page.navigate(&next);
                assert_eq!(page.start, end);
                assert!(page.parts.is_empty() && page.remaining() == BYTES);
            }
        }
        page.navigate(&json!([80, 40]));
        page.navigate(&json!([40, 0]));
        assert_eq!(page.start, 0);
        assert!(page.back.is_empty());
    }

    #[test]
    fn escaped_byte_limit_starts_next_page_exactly_at_first_omitted_patch() {
        let entries = entries(5);
        let mut page = Page::default();
        let big = "\n".repeat(524_200);
        assert!(page.load(&entries, |path, _| Ok(WorkingDiff::shared(
            json!({"path":path,"patch":big})
        ))));
        let end = page.next.unwrap();
        assert!(page.limited && (1..5).contains(&end));
        assert_eq!(page.parts.len(), end);
        assert!(page.remaining() < big.len());
        page.navigate(&json!([0, end]));
        assert!(page.load(&entries, patch));
        assert_eq!(
            page.content(&entries, true)["files"][0]["path"],
            format!("{end}.txt")
        );
        page.navigate(&json!([end, 0]));
        assert_eq!(page.start, 0);
    }

    #[test]
    fn refresh_checks_tokens_closing_or_retargeting_discards_view_state() {
        use proteus_extension::Extension;
        let mut git = Git::default();
        let mut files = entries(3);
        git.update(json!({"entries": files}));
        for view in ["doc", "other"] {
            git.change_pages
                .entry(view.to_owned())
                .or_default()
                .load(&files, patch);
        }
        files[1]["revision"] = json!("r2");
        git.update(json!({"entries":files}));
        assert_eq!(git.change_pages["doc"].parts.len(), 1);
        let mut prefix = Page::default();
        assert!(prefix.load(&files[..1], patch));
        assert_eq!(git.change_pages["doc"].remaining(), prefix.remaining());
        git.closed(&mut Host::default(), "doc");
        assert!(!git.change_pages.contains_key("doc"));
        assert_eq!(git.change_pages["other"].parts.len(), 1);
        files.swap(0, 2);
        git.update(json!({"entries":files}));
        assert!(git.change_pages.is_empty());
    }
}
