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

    // Return the displaced session so parking and mounting share one field list.
    fn mount(self, host: &mut Host) -> Self {
        use std::mem::replace;
        Self {
            snapshot_epoch: replace(&mut host.mounted_snapshot_epoch, self.snapshot_epoch),
            state: replace(&mut host.state, self.state),
            entries: replace(&mut host.entries, self.entries),
            entries_epoch: replace(&mut host.mounted_entries_epoch, self.entries_epoch),
            awaiting_snapshot: replace(&mut host.awaiting_snapshot, self.awaiting_snapshot),
            command_error: replace(&mut host.command_error, self.command_error),
            pending: replace(&mut host.pending, self.pending),
        }
    }
}

// Both parked SDK state and package instances use the same live window
// membership. The ordinary one-window path needs neither a set nor owned IDs.
pub(super) fn retain_live_sessions<T>(
    contexts: &HashMap<Arc<str>, Scope>,
    sessions: &mut HashMap<Option<String>, T>,
) {
    if sessions.is_empty() {
        return;
    }
    let before = sessions.len();
    let routes = contexts.values().map(|scope| scope.session.as_deref());
    // Skip a per-message index for a handful of session keys. Bound the
    // repeated scans so large multi-window sets still use the hash index.
    const DIRECT_KEYS: usize = 8;
    if sessions.len() <= DIRECT_KEYS || contexts.len() <= 1 {
        sessions.retain(|session, _| routes.clone().any(|route| route == session.as_deref()));
    } else {
        // Many windows can share one session. Do not let the iterator's
        // window count preallocate a much larger temporary session index.
        let mut live = HashSet::with_capacity(sessions.len().min(contexts.len()));
        for route in routes {
            live.insert(route);
        }
        #[cfg(test)]
        LIVE_ROUTE_CAPACITY.set(live.capacity());
        sessions.retain(|session, _| live.contains(&session.as_deref()));
    }
    if sessions.len() != before {
        contract_after_departure(sessions);
    }
}

#[cfg(test)]
thread_local! {
    static LIVE_ROUTE_CAPACITY: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Keep normal close/reopen traffic warm. Only release a burst-sized table
// when most slots are now spare, and leave room for the next arrivals.
fn contract_after_departure<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>) {
    let len = map.len();
    if map.capacity() > len.saturating_mul(4).max(28) {
        map.shrink_to(len.saturating_mul(2).max(16));
    }
}

impl Host {
    pub(super) fn activate_session(&mut self, session: Option<String>) -> bool {
        if self.session == session {
            return false;
        }
        self.sessions_need_prune = true;
        let target = self.sessions.remove(&session);
        self.mount_session(session, target)
    }

    fn mount_session(&mut self, session: Option<String>, target: Option<SessionContext>) -> bool {
        let fresh = target.is_none();
        let mut target = target.unwrap_or_default();
        if fresh {
            target.awaiting_snapshot = self.state.is_some();
        }
        let old = target.mount(self);
        let previous = std::mem::replace(&mut self.session, session);
        self.sessions.insert(previous, old);
        fresh
    }

    pub(super) fn activate_context(&mut self, context: &str) {
        if self.current_context.as_deref() != Some(context) {
            let id = self
                .contexts
                .get_key_value(context)
                .map_or_else(|| Arc::from(context), |(id, _)| Arc::clone(id));
            self.switch_context(id);
        }
    }

    pub(super) fn switch_context(&mut self, context: Arc<str>) {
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
                self.sessions_need_prune = true;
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
        let Some(route) = self.routes.get(view) else {
            return false;
        };
        if let Some(context) = route.switch_from(self.current_context.as_ref()) {
            self.switch_context(context);
        }
        true
    }

    pub(super) fn route_context(&mut self, kind: &str, message: &Value) -> Result {
        let context = message
            .opt_str("context")
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow!("{kind}.context is required"))?;
        if self.current_context.as_deref() == Some(context) {
            return Ok(());
        }
        if let Some((id, _)) = self.contexts.get_key_value(context) {
            self.switch_context(Arc::clone(id));
        } else if kind == "command_result" {
            // A late acknowledgement may reuse a live session route, but
            // cannot recreate its closed window.
            let target = self
                .contexts
                .iter()
                .find(|(_, scope)| scope.session.as_deref() == message.opt_str("session_dir"))
                .map(|(id, _)| id.clone());
            if let Some(target) = target
                && self.current_context.as_ref() != Some(&target)
            {
                self.switch_context(target);
            }
        } else {
            // The scope, active window and all mounted views share this ID.
            let context: Arc<str> = context.into();
            self.contexts.insert(
                Arc::clone(&context),
                Scope {
                    workspace: self.workspace.clone(),
                    session: self.session.clone(),
                    active_document: None,
                    ..Scope::default()
                },
            );
            if self.current_context.is_none() {
                self.current_context = Some(context);
            } else {
                self.switch_context(context);
            }
        }
        Ok(())
    }

    pub(super) fn route_view(&mut self, kind: &str, view: &str) -> Result {
        if !self.activate_view_context(view) {
            bail!("{kind} requires a live addressed view");
        }
        Ok(())
    }

    pub(super) fn view_session_key(&self, view: &str) -> &Option<String> {
        self.routes
            .get(view)
            .map_or(&self.session, |route| self.route_session_key(route))
    }

    pub(super) fn route_session_key(&self, route: &super::ViewRoute) -> &Option<String> {
        self.contexts
            .get(&route.context)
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
        if self
            .routes
            .values()
            .any(|route| route.context.as_ref() == context)
        {
            return;
        }
        if let Some(closed) = self.contexts.remove(context) {
            contract_after_departure(&mut self.contexts);
            self.sessions_need_prune = true;
            self.retire_orphan_http_reads(closed.session.as_deref());
        }
        if self.current_context.as_deref() == Some(context) {
            self.current_context = None;
            if let Some(next) = self.contexts.keys().next().cloned() {
                self.switch_context(next);
            } else {
                // A render may create the next context before its metadata
                // arrives. It must not inherit the closed window's folder.
                self.workspace = None;
                self.active_document = None;
            }
        }
    }

    pub(super) fn retire_orphan_http_reads(&mut self, session: Option<&str>) {
        #[cfg(feature = "http-api")]
        if !self
            .contexts
            .values()
            .any(|scope| scope.session.as_deref() == session)
        {
            // Completed reads no longer have a polling tick to retire them.
            // Free the session's cache budget unless a sibling still uses it.
            self.http_reads.get_mut().invalidate(session);
        }
        #[cfg(not(feature = "http-api"))]
        let _ = session;
    }

    pub(super) fn prune_sessions(&mut self) {
        // Contexts may arrive just before their first render, so keep their
        // mounted session until close_context removes the route explicitly.
        let unbound = self.current_context.is_none() && self.contexts.is_empty();
        // Stream frames may switch the mounted session without removing its
        // last context. Only membership changes can leave parked state orphaned.
        if !std::mem::take(&mut self.sessions_need_prune) && !unbound {
            return;
        }
        self.session_prune_epoch = self.session_prune_epoch.wrapping_add(1);
        retain_live_sessions(&self.contexts, &mut self.sessions);
        if unbound {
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
        let window_id = host.contexts.get_key_value("b").unwrap().0.as_ptr();
        host.activate_context("b");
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
    fn mounted_views_share_one_id_per_scope_and_release_it_on_close() {
        struct Fixture;
        impl Extension for Fixture {
            fn render(&mut self, _: &mut Host, _: &str, _: Surface, _: Option<&str>) -> Result {
                Ok(())
            }
        }

        let mut host = Host::default();
        let mut ext = Fixture;
        let a = format!("window:{}:{}", "α".repeat(128), "left");
        let b = format!("window:{}:{}", "α".repeat(128), "right");
        let open = |host: &mut Host, ext: &mut Fixture, which: &str, view: &str| {
            host.handle(
                ext,
                json!({"type":"render","context":which,"view":view,"surface":"panel"}),
            )
            .unwrap()
        };
        for i in 0..256 {
            open(&mut host, &mut ext, &a, &format!("left-{i}"));
            open(&mut host, &mut ext, &b, &format!("right-{i}"));
        }
        let (left, _) = host.contexts.get_key_value(a.as_str()).unwrap();
        let (right, _) = host.contexts.get_key_value(b.as_str()).unwrap();
        assert!(!Arc::ptr_eq(left, right));
        assert!(Arc::ptr_eq(host.current_context.as_ref().unwrap(), right));
        for (view, route) in &host.routes {
            let owner = if view.starts_with("left") {
                left
            } else {
                right
            };
            assert!(Arc::ptr_eq(&route.context, owner));
        }
        let weak = Arc::downgrade(left);
        host.handle(&mut ext, json!({"type":"close_context","context":a}))
            .unwrap();
        assert!(weak.upgrade().is_some(), "mounted scope cannot close");
        for i in 0..256 {
            let view = format!("left-{i}");
            host.handle(&mut ext, json!({"type":"rehost","context":b,"view":view}))
                .unwrap();
            let right = host.contexts.get_key_value(b.as_str()).unwrap().0;
            assert!(Arc::ptr_eq(&host.routes[view.as_str()].context, right));
        }
        host.handle(&mut ext, json!({"type":"close_context","context":a}))
            .unwrap();
        assert!(
            weak.upgrade().is_none(),
            "rehost must release the old scope ID"
        );
        assert_eq!(host.contexts.len(), 1);
        open(&mut host, &mut ext, &a, "reopened");
        assert!(weak.upgrade().is_none());
        let left = host.contexts.get_key_value(a.as_str()).unwrap().0;
        assert!(Arc::ptr_eq(&host.routes["reopened"].context, left));
    }

    #[test]
    fn a_failed_render_leaves_pruning_due_until_the_next_successful_frame() {
        struct Idle;
        impl Extension for Idle {
            fn render(&mut self, _: &mut Host, _: &str, _: Surface, _: Option<&str>) -> Result {
                Ok(())
            }
        }

        let mut host = Host::default();
        let mut extension = Idle;
        for (window, session) in [("right", "/sibling"), ("left", "/old")] {
            host.handle(
                &mut extension,
                json!({"type":"context","context":window,"session_dir":session}),
            )
            .unwrap();
        }
        let old = Some("/old".to_owned());
        let sibling = Some("/sibling".to_owned());
        assert!(host.sessions.contains_key(&sibling));
        assert!(!host.sessions_need_prune);

        // Legacy content validation happens after the window changes session.
        let result = host.handle(
            &mut extension,
            json!({"type":"render","context":"left","view":"code",
                "surface":"content","session_dir":"/new"}),
        );
        assert!(result.is_err());
        assert!(host.sessions_need_prune);
        assert!(host.sessions.contains_key(&old));

        host.handle(
            &mut extension,
            json!({"type":"session_update","context":"left","session_dir":"/new",
                "update":{"type":"entries","start":0,"removed":0,"entries":[]}}),
        )
        .unwrap();
        assert!(!host.sessions_need_prune);
        assert!(!host.sessions.contains_key(&old));
        assert!(host.sessions.contains_key(&sibling));
    }

    #[test]
    fn reopening_a_context_cannot_inherit_the_closed_windows_workspace() {
        #[derive(Default)]
        struct Fixture(Vec<Option<String>>);
        impl Extension for Fixture {
            fn render(&mut self, host: &mut Host, _: &str, _: Surface, _: Option<&str>) -> Result {
                self.0.push(host.workspace.clone());
                Ok(())
            }
        }

        let mut host = Host::default();
        let mut ext = Fixture::default();
        for frame in [
            json!({"type":"context","context":"peer","workspace":"/peer-project"}),
            json!({"type":"context","context":"old","workspace":"/old-project"}),
            json!({"type":"close_context","context":"old"}),
            json!({"type":"render","context":"peer","view":"peer-panel","surface":"panel"}),
            json!({"type":"close","view":"peer-panel"}),
            json!({"type":"close_context","context":"peer"}),
            json!({"type":"render","context":"new","view":"new-panel","surface":"panel"}),
            json!({"type":"context","context":"new","workspace":"/new-project"}),
            json!({"type":"render","context":"new","view":"new-panel","surface":"panel"}),
        ] {
            host.handle(&mut ext, frame).unwrap();
        }
        assert_eq!(
            ext.0,
            [
                Some("/peer-project".into()),
                None,
                Some("/new-project".into())
            ]
        );
    }

    #[test]
    fn shared_session_windows_do_not_size_prune_storage_by_window_count() {
        let contexts = (0..4096).map(|index| {
            let session = match index % 3 {
                0 => Some("/shared/a".into()),
                1 => Some("/shared/b".into()),
                _ => None,
            };
            (
                Arc::from(format!("window-{index}")),
                Scope { session, ..Scope::default() },
            )
        }).collect();
        let mut sessions: HashMap<_, _> = (0..9)
            .map(|index| (Some(format!("/retired/{index}")), index))
            .collect();
        sessions.extend([
            (Some("/shared/a".into()), 11),
            (Some("/shared/b".into()), 22),
            (None, 33),
        ]);

        LIVE_ROUTE_CAPACITY.set(0);
        retain_live_sessions(&contexts, &mut sessions);
        assert_eq!(
            sessions,
            HashMap::from([
                (Some("/shared/a".into()), 11),
                (Some("/shared/b".into()), 22),
                (None, 33),
            ])
        );
        let capacity = LIVE_ROUTE_CAPACITY.get();
        eprintln!("{} windows, {} kept sessions, {capacity} scratch slots", contexts.len(), sessions.len());
        assert!((3..=28).contains(&capacity), "temporary route index had {capacity} slots");
    }

    #[test]
    fn pruning_distinguishes_no_window_no_session_and_an_empty_session_id() {
        fn kept(routes: &[Option<&str>], keys: &[Option<&str>]) -> Vec<Option<String>> {
            let contexts = routes
                .iter()
                .enumerate()
                .map(|(i, session)| {
                    (
                        Arc::from(i.to_string()),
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
