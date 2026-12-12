//! Window metadata is small and per context. Session projections have one
//! owner per session, mounted into Host with moves rather than transcript
//! clones when callbacks switch windows.

use super::*;

#[derive(Default)]
pub(super) struct Scope {
    pub(super) workspace: Option<String>,
    pub(super) session: Option<String>,
    pub(super) active_document: Option<Value>,
    pub(super) visual: super::visual_preferences::VisualState,
}

#[derive(Default)]
pub(super) struct SessionContext {
    snapshot_epoch: u64,
    state: Option<Value>,
    entries: Vec<Value>,
    entries_epoch: u64,
    awaiting_snapshot: bool,
    command_error: Option<String>,
    pending: PendingSettings,
}

impl SessionContext {
    pub(super) fn pending(&self) -> &PendingSettings {
        &self.pending
    }

    fn take(host: &mut Host) -> Self {
        Self {
            snapshot_epoch: std::mem::take(&mut host.mounted_snapshot_epoch),
            state: host.state.take(),
            entries: std::mem::take(&mut host.entries),
            entries_epoch: std::mem::take(&mut host.mounted_entries_epoch),
            awaiting_snapshot: std::mem::take(&mut host.awaiting_snapshot),
            command_error: host.command_error.take(),
            pending: std::mem::take(&mut host.pending),
        }
    }
    fn mount(self, host: &mut Host) {
        host.mounted_snapshot_epoch = self.snapshot_epoch;
        host.state = self.state;
        host.entries = self.entries;
        host.mounted_entries_epoch = self.entries_epoch;
        host.awaiting_snapshot = self.awaiting_snapshot;
        host.command_error = self.command_error;
        host.pending = self.pending;
    }
}

// Both parked SDK state and package instances use the same live window
// membership. The ordinary one-window path needs neither a set nor owned IDs.
pub(super) fn retain_live_sessions<T>(
    contexts: &HashMap<String, Scope>,
    sessions: &mut HashMap<Option<String>, T>,
) {
    if sessions.is_empty() {
        return;
    }
    let routes = contexts.values().map(|scope| scope.session.as_deref());
    // Skip a per-message index for a handful of session keys. Bound the
    // repeated scans so large multi-window sets still use the hash index.
    const DIRECT_KEYS: usize = 8;
    if sessions.len() <= DIRECT_KEYS || contexts.len() <= 1 {
        sessions.retain(|session, _| routes.clone().any(|route| route == session.as_deref()));
    } else {
        let live: HashSet<_> = routes.collect();
        sessions.retain(|session, _| live.contains(&session.as_deref()));
    }
}

impl Host {
    pub(super) fn activate_session(&mut self, session: Option<String>) -> bool {
        if self.session == session {
            return false;
        }
        let target = self.sessions.remove(&session);
        self.mount_session(session, target)
    }

    fn mount_session(&mut self, session: Option<String>, target: Option<SessionContext>) -> bool {
        let had_state = self.state.is_some();
        let old = SessionContext::take(self);
        let previous = std::mem::replace(&mut self.session, session);
        self.sessions.insert(previous, old);
        let fresh = target.is_none();
        let mut target = target.unwrap_or_default();
        if fresh {
            target.awaiting_snapshot = had_state;
        }
        target.mount(self);
        fresh
    }

    // Borrow incoming IDs for the fast path. A routed view may already own
    // its window ID; move that allocation into current_context on a switch.
    pub(super) fn activate_context(&mut self, context: impl AsRef<str> + Into<String>) {
        if self.current_context.as_deref() != Some(context.as_ref()) {
            self.switch_context(context.into());
        }
    }

    fn switch_context(&mut self, context: String) {
        if let Some(previous) = self
            .current_context
            .as_ref()
            .and_then(|id| self.contexts.get_mut(id))
        {
            previous.workspace = self.workspace.take();
            previous.active_document = self.active_document.take();
            // change_session normally updated the route already.
            if previous.session != self.session {
                previous.session = self.session.clone();
            }
        }
        let Some(scope) = self.contexts.get_mut(&context) else {
            return;
        };
        self.workspace = scope.workspace.take();
        self.active_document = scope.active_document.take();
        self.current_context = Some(context);
        if self.session != scope.session {
            // A parked chat already owns its path. Move it back with its state;
            // only a new session needs a copy of the window's route.
            let (session, target) = match self.sessions.remove_entry(&scope.session) {
                Some((session, state)) => (session, Some(state)),
                None => (scope.session.clone(), None),
            };
            self.mount_session(session, target);
        }
    }

    /// Resolve the view's owner without copying an already active window ID.
    pub(super) fn activate_view_context(&mut self, view: &str) -> bool {
        let Some(context) = self.view_contexts.get(view) else {
            return false;
        };
        if self.current_context.as_ref() != Some(context) {
            self.switch_context(context.clone());
        }
        true
    }

    pub(super) fn route_message(&mut self, message: &Value) -> Result {
        let kind = message.str("type");
        if matches!(
            kind,
            "context"
                | "session_snapshot"
                | "session_update"
                | "event"
                | "render"
                | "command_result"
        ) {
            let context = message
                .opt_str("context")
                .filter(|id| !id.is_empty())
                .ok_or_else(|| anyhow!("{kind}.context is required"))?;
            if kind == "command_result" && !self.contexts.contains_key(context) {
                // A command can finish after its originating surface moved
                // and the source context closed. Reuse the live session route;
                // never resurrect a window just to acknowledge an old command.
                let target = self
                    .contexts
                    .iter()
                    .find(|(_, scope)| scope.session.as_deref() == message.opt_str("session_dir"))
                    .map(|(id, _)| id.clone());
                if let Some(target) = target {
                    self.activate_context(target);
                }
                return Ok(());
            }
            if !self.contexts.contains_key(context) {
                self.contexts.insert(
                    context.into(),
                    Scope {
                        workspace: self.workspace.clone(),
                        session: self.session.clone(),
                        active_document: None,
                        ..Scope::default()
                    },
                );
                if self.current_context.is_none() {
                    self.current_context = Some(context.into());
                }
            }
            self.activate_context(context);
        } else if matches!(kind, "action" | "close") {
            let view = message.str("view");
            if !self.activate_view_context(view) {
                bail!("{kind} requires a live addressed view");
            }
        }
        Ok(())
    }

    pub(super) fn view_session_key(&self, view: &str) -> &Option<String> {
        self.view_contexts
            .get(view)
            .and_then(|context| self.contexts.get(context))
            .map_or(&self.session, |scope| &scope.session)
    }

    pub(super) fn view_session(&self, view: &str) -> Option<&str> {
        self.view_session_key(view).as_deref()
    }

    pub(super) fn acknowledge(&mut self, session: Option<&str>, id: &str) -> bool {
        if self.session.as_deref() == session {
            self.pending.acknowledge(id)
        } else {
            self.sessions
                .get_mut(&session.map(str::to_owned))
                .is_some_and(|state| state.pending.acknowledge(id))
        }
    }

    pub(super) fn close_context(&mut self, context: &str) {
        if self.view_contexts.values().any(|id| id == context) {
            return;
        }
        self.contexts.remove(context);
        if self.current_context.as_deref() == Some(context) {
            self.current_context = None;
            if let Some(next) = self.contexts.keys().next().cloned() {
                self.switch_context(next);
            } else {
                self.active_document = None;
            }
        }
    }

    pub(super) fn prune_sessions(&mut self) {
        // Contexts may arrive just before their first render, so keep their
        // mounted session until close_context removes the route explicitly.
        retain_live_sessions(&self.contexts, &mut self.sessions);
        if self.current_context.is_none() && self.contexts.is_empty() {
            self.session = None;
            SessionContext::default().mount(self);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parking_moves_the_existing_session_key_with_its_state() {
        let mut host = Host::default();
        let key = format!("/workspace/{}", "session".repeat(32));
        let pointer = key.as_ptr();
        assert!(host.activate_session(Some(key)));
        host.state = Some(json!({"fixture":"one"}));
        host.entries = vec![json!({"fixture":"entry"})];
        let entries = host.entries.as_ptr();
        assert!(host.activate_session(Some("/second".into())));
        assert!(host.awaiting_snapshot);
        let parked = host.sessions.keys().find_map(Option::as_ref).unwrap();
        assert_eq!(parked.as_ptr(), pointer);
        let next = parked.clone();
        assert!(!host.activate_session(Some(next)));
        assert_eq!(host.entries.as_ptr(), entries);
        assert_eq!(host.state, Some(json!({"fixture":"one"})));
        assert!(!host.activate_session(host.session.clone()));
    }

    #[test]
    fn switching_windows_reuses_the_parked_path_and_keeps_each_window_route() {
        let mut host = Host::default();
        for (window, path) in [("a", "/one"), ("b", "/two"), ("peer", "/one")] {
            host.contexts.insert(
                window.into(),
                Scope {
                    session: Some(path.into()),
                    ..Scope::default()
                },
            );
        }
        host.activate_context("a");
        let route = host.contexts["a"].session.as_ref().unwrap().as_ptr();
        let path = host.session.as_ref().unwrap().as_ptr();
        host.entries.push(json!("first"));
        let entries = host.entries.as_ptr();
        let destination = String::from("b");
        let window_id = destination.as_ptr();
        host.activate_context(destination);
        assert_eq!(host.current_context.as_ref().unwrap().as_ptr(), window_id);
        assert_eq!(host.contexts["a"].session.as_ref().unwrap().as_ptr(), route);
        assert!(host.entries.is_empty());
        host.entries.push(json!("second"));
        for window in ["peer", "a"] {
            host.activate_context(window);
            assert_eq!(host.session.as_ref().unwrap().as_ptr(), path);
            assert_eq!(host.entries.as_ptr(), entries);
        }
        host.activate_context("b");
        assert_eq!(host.entries, [json!("second")]);
    }

    #[test]
    fn pruning_distinguishes_no_window_no_session_and_an_empty_session_id() {
        fn kept(routes: &[Option<&str>], keys: &[Option<&str>]) -> Vec<Option<String>> {
            let contexts = routes
                .iter()
                .enumerate()
                .map(|(i, session)| {
                    (
                        i.to_string(),
                        Scope {
                            session: session.map(str::to_owned),
                            ..Scope::default()
                        },
                    )
                })
                .collect();
            let mut sessions = keys
                .iter()
                .map(|key| (key.map(str::to_owned), ()))
                .collect();
            retain_live_sessions(&contexts, &mut sessions);
            let mut keys: Vec<_> = sessions.into_keys().collect();
            keys.sort_unstable();
            keys
        }

        let keys = [None, Some(""), Some("/one"), Some("/orphan")];
        assert!(kept(&[], &keys).is_empty());
        assert_eq!(kept(&[None], &keys), [None]);
        assert_eq!(kept(&[Some("")], &keys), [Some(String::new())]);
        assert!(kept(&[Some("/one")], &[]).is_empty());
        assert_eq!(kept(&[Some("/one"), None, Some("/one")], &[None]), [None]);
        assert!(kept(&[Some("/one"), None], &[Some("")]).is_empty());
        assert_eq!(
            kept(&[Some("/one"), Some("/one")], &[Some("/one"), Some("/two")]),
            [Some("/one".into())]
        );
        assert_eq!(kept(&[Some("/one"), None], &[None, Some("")]), [None]);
        let mut many = keys.to_vec();
        many.extend(["a", "b", "c", "d", "e", "f"].map(Some));
        assert_eq!(
            kept(&[Some("a"), Some("a"), Some(""), None], &many),
            [None, Some(String::new()), Some("a".into())]
        );
        assert_eq!(
            kept(&[Some("/one"), None, Some("/one")], &keys),
            [None, Some("/one".into())]
        );
    }
}
