//! Exact document-argument changes preserve the client's tab/pane ownership.
use super::*;

// The synchronous writer only needs to borrow the route and opaque arguments.
// A document command is not a view update and carries no content ACK.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Command<'a> {
    OpenDocument {
        context: Option<&'a str>,
        view: Option<&'a str>,
        argument: &'a str,
        preview: bool,
        focus: bool,
    },
    RetargetDocument {
        context: &'a str,
        from: &'a str,
        to: &'a str,
    },
}

impl Host {
    pub fn open_document(&self, argument: &str, preview: bool, focus: bool) {
        self.send_ref(&Command::OpenDocument {
            context: self.current_context.as_deref(),
            view: self.current_view(),
            argument,
            preview,
            focus,
        });
    }

    /// Open a document from a completed operation in its still-mounted source
    /// view, not the callback currently delivering the result. A moved view
    /// follows its own window only within the operation's session.
    pub fn open_document_for(&self, view: &str, argument: &str, preview: bool, focus: bool) {
        if let Some(route) = self.routes.get(view)
            && self
                .contexts
                .get(&route.context)
                .is_some_and(|scope| scope.session == self.session)
        {
            self.send_ref(&Command::OpenDocument {
                context: Some(&route.context),
                view: Some(view),
                argument,
                preview,
                focus,
            });
        }
    }

    /// A single selection replaces the shared preview tab; double click or
    /// Enter (`open`) retains the document and moves focus into it.
    /// Other events belong to the source widget and must not replace a preview.
    pub fn browse_document(&self, argument: &str, event: &str) {
        match event {
            "select" | "preview" => self.open_document(argument, true, false),
            "open" => self.open_document(argument, false, true),
            _ => {}
        }
    }

    /// Retarget this package's documents in the addressed session, including
    /// sibling windows. Arguments are opaque; file/folder semantics belong to
    /// the package, which sends one exact pair for each affected argument.
    pub fn retarget_document(&mut self, from: &str, to: &str) -> Result {
        if !self.has_feature("documents.retarget.v1") {
            bail!("host does not support document retargeting");
        }
        let context = self
            .current_context
            .as_deref()
            .ok_or_else(|| anyhow!("document retarget requires an addressed context"))?;
        if from == to {
            return Ok(());
        }
        let mut target = None;
        for route in self.routes.values_mut() {
            if route.surface != Some(Surface::Document)
                || route.argument.as_deref().map(String::as_str) != Some(from)
            {
                continue;
            }
            let session = self
                .contexts
                .get(&route.context)
                .and_then(|scope| scope.session.as_deref());
            if session == self.session.as_deref() {
                route.argument = Some(Arc::clone(
                    target.get_or_insert_with(|| Arc::new(to.to_owned())),
                ));
                // The next render already sees the new argument; discard the old root here.
                route.publication = Publication::default();
            }
        }
        if self.active_document.as_ref().and_then(Value::as_str) == Some(from) {
            self.active_document = Some(Value::String(to.to_owned()));
        }
        for scope in self.contexts.values_mut() {
            if scope.session == self.session
                && scope.active_document.as_ref().and_then(Value::as_str) == Some(from)
            {
                scope.active_document = Some(Value::String(to.to_owned()));
            }
        }
        self.send_ref(&Command::RetargetDocument { context, from, to });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browsing_only_emits_document_commands_for_navigation_events() {
        let mut host = Host::default();
        host.current_context = Some("window".into());
        host.callback = Some(Callback::Addressed("changes".into()));
        for action in ["expand", "collapse", "check", "unknown", ""] {
            host.browse_document("not-a-navigation.rs", action);
        }
        assert!(
            host.sent.borrow().is_empty(),
            "non-navigation event replaced the active preview"
        );

        for (event, preview, focus) in [
            ("select", true, false),
            ("preview", true, false),
            ("open", false, true),
        ] {
            host.browse_document("wanted.rs", event);
            assert_eq!(
                host.sent.borrow_mut().pop(),
                Some(
                    json!({"type":"open_document","context":"window","view":"changes",
                    "argument":"wanted.rs","preview":preview,"focus":focus})
                ),
            );
        }
    }

    #[test]
    fn retarget_preserves_surfaces_and_sequences_and_excludes_other_sessions() {
        let mut host = Host::default();
        host.features.insert("documents.retarget.v1".into());
        host.current_context = Some("first".into());
        host.session = Some("/one".into());
        host.active_document = Some(json!("old"));
        for (context, session) in [("first", "/one"), ("sibling", "/one"), ("other", "/two")] {
            host.contexts.insert(
                context.into(),
                Scope {
                    session: Some(session.into()),
                    active_document: Some(json!("old")),
                    ..Scope::default()
                },
            );
            let route = host.fixture_view(context, Surface::Document);
            route.context = context.into();
            route.argument = Some(Arc::new("old".into()));
            route.sequence = 17;
            host.show(context, ui::text("old"));
        }
        host.retarget_document("old", "new").unwrap();
        for view in ["first", "sibling"] {
            assert_eq!(host.argument(view), Some("new"));
            assert!(!host.is_shown(view));
            assert_eq!(host.surface(view), Some(Surface::Document));
            assert_eq!(host.sequence(view), 17);
        }
        assert!(std::ptr::eq(
            host.argument("first").unwrap(),
            host.argument("sibling").unwrap(),
        ));
        assert_eq!(host.argument("other"), Some("old"));
        assert!(host.is_shown("other"));
        assert_eq!(host.contexts["other"].active_document, Some(json!("old")));
        assert_eq!(host.active_document, Some(json!("new")));
        assert_eq!(
            host.sent.borrow().last().unwrap(),
            &json!({
                "type":"retarget_document", "context":"first", "from":"old", "to":"new"
            })
        );
    }

    #[test]
    fn deferred_open_uses_the_originating_view_only_in_the_same_session() {
        let mut host = Host::default();
        host.session = Some("/one".into());
        host.current_context = Some("observer".into());
        host.callback = Some(Callback::Addressed("observer.panel".into()));
        for (context, session) in [("owner", "/one"), ("unrelated", "/two")] {
            host.contexts.insert(
                context.into(),
                Scope {
                    session: Some(session.into()),
                    ..Scope::default()
                },
            );
            host.fixture_view(&format!("{context}.panel"), Surface::Panel)
                .context = context.into();
        }
        host.open_document_for("closed", "first.rs", false, true);
        host.open_document_for("unrelated.panel", "first.rs", false, true);
        assert!(host.sent.borrow().is_empty());
        host.open_document_for("owner.panel", "first.rs", false, true);
        assert_eq!(
            host.sent.borrow().as_slice(),
            [json!({
                "type": "open_document", "context": "owner", "view": "owner.panel",
                "argument": "first.rs", "preview": false, "focus": true
            })]
        );
    }

    #[test]
    fn unsupported_retarget_does_not_change_arguments() {
        let mut host = Host::default();
        host.fixture_view("doc", Surface::Document).argument = Some(Arc::new("old".into()));
        assert!(host.retarget_document("old", "new").is_err());
        assert_eq!(host.argument("doc"), Some("old"));
        assert!(host.sent.borrow().is_empty());
    }
}
