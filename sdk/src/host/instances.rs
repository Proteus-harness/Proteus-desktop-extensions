//! Package state belongs to a session, not to whichever window rendered
//! last. One process retains one instance per live session, shared by that
//! session's surfaces, including surfaces moved to a second window.

use super::{scopes::retain_live_sessions, *};

pub(super) struct Instances<E> {
    initial: Option<E>,
    sessions: HashMap<Option<String>, E>,
    pruned_epoch: Option<u64>,
    #[cfg(test)]
    prune_passes: usize,
}

impl<E: Extension + Default> Instances<E> {
    pub(super) fn new(extension: E) -> Self {
        Self {
            initial: Some(extension),
            sessions: HashMap::new(),
            pruned_epoch: None,
            #[cfg(test)]
            prune_passes: 0,
        }
    }
    fn with_host<R>(&mut self, host: &mut Host, call: impl FnOnce(&mut E, &mut Host) -> R) -> R {
        // Most callbacks address an existing instance. Only a new session needs
        // an owned key; invoke here so the borrowed lookup stays on the hot path.
        let extension = match self.sessions.get_mut(&host.session) {
            Some(extension) => extension,
            None => {
                // A callback can introduce an instance before an ordinary
                // host membership sweep; check this new key even if the
                // host's previous sweep is still current.
                self.pruned_epoch = None;
                self.sessions
                    .entry(host.session.clone())
                    .or_insert_with(|| self.initial.take().unwrap_or_default())
            }
        };
        call(extension, host)
    }

    pub(super) fn session_poll(&self, session: &Option<String>) -> Option<Duration> {
        self.sessions.get(session)?.poll()
    }

    pub(super) fn session_poll_ready(&self, session: &Option<String>) -> bool {
        self.sessions
            .get(session)
            .is_some_and(|extension| extension.poll().is_some() && extension.poll_ready())
    }

    pub(super) fn prune(&mut self, host: &Host) {
        // Most inputs touch state, not the set of sessions. A handler may
        // return early before sweeping Host, so a dirty route still wins.
        if !host.sessions_need_prune && self.pruned_epoch == Some(host.session_prune_epoch) {
            return;
        }
        self.pruned_epoch = Some(host.session_prune_epoch);
        #[cfg(test)]
        {
            self.prune_passes += 1;
        }
        retain_live_sessions(&host.contexts, &mut self.sessions);
    }
    #[cfg(test)]
    pub(super) fn count(&self) -> usize {
        self.sessions.len()
    }
}

impl<E: Extension + Default> Extension for Instances<E> {
    fn render(
        &mut self,
        host: &mut Host,
        view: &str,
        surface: Surface,
        argument: Option<&str>,
    ) -> Result {
        self.with_host(host, |extension, host| {
            extension.render(host, view, surface, argument)
        })
    }
    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        self.with_host(host, |extension, host| {
            extension.action(host, view, action, value)
        })
    }
    fn event(&mut self, host: &mut Host, event: &str) {
        self.with_host(host, |extension, host| extension.event(host, event));
    }
    fn session_changed(&mut self, host: &mut Host) {
        self.with_host(host, E::session_changed);
    }
    fn closed(&mut self, host: &mut Host, view: &str) {
        self.with_host(host, |extension, host| extension.closed(host, view));
    }
}

#[cfg(test)]
mod fresh_session_tests {
    use super::*;

    #[derive(Default)]
    struct Used(bool);

    impl Extension for Used {
        fn render(&mut self, _: &mut Host, _: &str, _: Surface, _: Option<&str>) -> Result {
            self.0 = true;
            Ok(())
        }

        fn session_changed(&mut self, _: &mut Host) {
            assert!(!self.0, "a fresh route must use a new instance");
        }
    }

    #[test]
    fn closing_a_window_wave_reclaims_host_and_package_maps() {
        let mut host = Host::default();
        let mut instances = Instances::new(Used::default());
        let mut handle = |frame| {
            host.handle(&mut instances, frame).unwrap();
            instances.prune(&host);
            (
                host.contexts.capacity(),
                host.sessions.capacity(),
                instances.sessions.capacity(),
            )
        };
        let mut peak = (0, 0, 0);
        for n in 0..512 {
            peak = handle(json!({"type":"context","context":format!("w{n}"),
                "session_dir":format!("/session-{n}")}));
        }
        assert!(peak.0 >= 512 && peak.1 >= 511 && peak.2 >= 512, "{peak:?}");
        handle(json!({"type":"render","context":"w511","view":"survivor",
            "session_dir":"/session-511","surface":"panel"}));
        let mut remaining = peak;
        for n in 0..511 {
            remaining = handle(json!({"type":"close_context","context":format!("w{n}")}));
        }
        assert!(
            remaining.0 <= 28 && remaining.1 <= 28 && remaining.2 <= 28,
            "retained capacities after {peak:?}: {remaining:?}"
        );
        assert!(instances.sessions[&Some("/session-511".into())].0);
        assert_eq!(host.contexts.len(), 1);
        assert_eq!(host.session.as_deref(), Some("/session-511"));
        host.handle(
            &mut instances,
            json!({"type":"context","context":"w0",
            "session_dir":"/session-0"}),
        )
        .unwrap();
        instances.prune(&host);
        assert!(!instances.sessions[&Some("/session-0".into())].0);
        assert!(instances.sessions[&Some("/session-511".into())].0);
    }

    #[test]
    fn session_state_stream_does_not_sweep_unchanged_package_membership() {
        let mut host = Host::default();
        let mut instances = Instances::new(Used::default());
        let mut handle = |frame| {
            host.handle(&mut instances, frame).unwrap();
            instances.prune(&host);
            (instances.count(), instances.prune_passes)
        };
        for n in 0..32 {
            handle(json!({"type":"context","context":format!("w{n}"),
                "session_dir":format!("/session-{n}")}));
        }
        let (initial, passes) = handle(json!({"type":"context","context":"peer",
            "session_dir":"/session-31"}));
        assert_eq!(initial, 32);

        let mut checked = passes;
        for n in 0..512 {
            let (live, scans) = handle(json!({"type":"session_update","context":"peer",
                "session_dir":"/session-31","update":{"type":"state","state":{"turn":n}}}));
            assert_eq!(live, 32);
            checked = scans;
        }
        assert_eq!(checked - passes, 0, "state-only frames rescanned mounted session membership");
        assert_eq!(handle(json!({"type":"close_context","context":"w31"})).0, 32);
        assert_eq!(handle(json!({"type":"close_context","context":"peer"})).0, 31);
        assert_eq!(handle(json!({"type":"close_context","context":"w0"})).0, 30);
    }

    #[test]
    fn fresh_session_dispatch_does_not_reset_a_parked_sibling() {
        let mut host = Host::default();
        let mut instances = Instances::new(Used::default());
        for (kind, window, session, view) in [
            ("context", "left", "/a", ""),
            ("render", "left", "/a", "left"),
            ("context", "right", "/a", ""),
            ("render", "right", "/a", "right"),
            ("context", "left", "/b", ""),
            ("render", "left", "/b", "left"),
            ("context", "left", "/a", ""),
            ("render", "left", "/a", "left"),
        ] {
            host.handle(
                &mut instances,
                json!({"type": kind, "context": window, "session_dir": session,
                    "view": view, "surface": "panel"}),
            )
            .unwrap();
            instances.prune(&host);
        }
        assert!(instances.sessions[&Some("/a".to_owned())].0);
        assert!(!instances.sessions.contains_key(&Some("/b".to_owned())));
    }
}
