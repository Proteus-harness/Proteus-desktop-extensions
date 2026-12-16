//! Package state belongs to a session, not to whichever window rendered
//! last. One process retains one instance per live session, shared by that
//! session's surfaces, including surfaces moved to a second window.

use super::{scopes::retain_live_sessions, *};

pub(super) struct Instances<E> {
    initial: Option<E>,
    sessions: HashMap<Option<String>, E>,
}

impl<E: Extension + Default> Instances<E> {
    pub(super) fn new(extension: E) -> Self {
        Self {
            initial: Some(extension),
            sessions: HashMap::new(),
        }
    }
    fn with_host<R>(&mut self, host: &mut Host, call: impl FnOnce(&mut E, &mut Host) -> R) -> R {
        // Most callbacks address an existing instance. Only a new session needs
        // an owned key; invoke here so the borrowed lookup stays on the hot path.
        let extension = match self.sessions.get_mut(&host.session) {
            Some(extension) => extension,
            None => self
                .sessions
                .entry(host.session.clone())
                .or_insert_with(|| self.initial.take().unwrap_or_default()),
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
