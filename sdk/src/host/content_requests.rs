//! Optional protocol-4 request accounting. This does not opt a renderer into
//! intermediate source publication or change the source/clipboard contract.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) const FEATURE: &str = "surfaces.content.render_ack.v1";

#[derive(Default)]
pub(super) struct ContentRequests {
    pub(super) enabled: bool,
    active: Option<Request>,
}

struct Request {
    id: String,
    view: String,
    session: Option<String>,
    revision: Option<u64>,
    sequence: u64,
    shown: AtomicBool,
    failed: AtomicBool,
}

#[derive(Serialize)]
pub(super) struct ContentRender<'a> {
    request_id: Option<&'a str>,
}

fn token(message: &Value, field: &str) -> Result<String> {
    message
        .opt_str(field)
        .filter(|value| {
            !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
        })
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("invalid {field}"))
}

impl Host {
    pub(super) fn enable_content_render_ack(&mut self, message: &Value) -> Result {
        if !self.features.contains(FEATURE) || self.content_requests.enabled {
            bail!("content render acknowledgement was not offered or is already enabled");
        }
        let nonce = token(message, "nonce")?;
        // The handler runs after every earlier stdin frame; stdout is ordered.
        self.content_requests.enabled = true;
        self.send(json!({"type":"content_render_ack_ready", "nonce":nonce}));
        Ok(())
    }

    fn addressed_render(&self, view: &str) -> Option<&Request> {
        self.content_requests
            .active
            .as_ref()
            .filter(|request| self.rendering_view() == Some(view) && request.view == view)
    }

    pub(super) fn content_render_metadata(&self, view: &str) -> Option<ContentRender<'_>> {
        (self.content_requests.enabled && self.surface(view) == Some(Surface::Content)).then(|| {
            ContentRender {
                request_id: self
                    .addressed_render(view)
                    .map(|request| request.id.as_str()),
            }
        })
    }

    pub(super) fn record_content_output(&self, view: &str, failed: bool) {
        if let Some(request) = self.addressed_render(view) {
            if failed {
                request.failed.store(true, Ordering::Relaxed);
            } else {
                request.shown.store(true, Ordering::Relaxed);
            }
        }
    }

    pub(super) fn handle_content_request(
        &mut self,
        extension: &mut dyn Extension,
        message: Value,
    ) -> Result {
        // Capture before routing/content validation: a valid request envelope
        // still completes when its payload or context is invalid.
        let id = token(&message, "render_request_id")?;
        let view = message
            .opt_str("view")
            .filter(|view| !view.is_empty())
            .ok_or_else(|| anyhow!("render.view is required"))?
            .to_owned();
        let session = match message.get("session_dir") {
            None | Some(Value::Null) => None,
            Some(Value::String(session)) => Some(session.clone()),
            _ => bail!("invalid render.session_dir"),
        };
        let revision = message.at("content").at("source_revision").as_u64();
        let sequence = self.sequence(&view);
        self.content_requests.active = Some(Request {
            id,
            view,
            session,
            revision,
            sequence,
            shown: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        });
        let previous_view = self.current_view.clone();
        let previous_rendering = std::mem::take(&mut self.inside_render);
        let result = guard(|| self.handle_message(extension, message));
        self.current_view = previous_view;
        self.inside_render = previous_rendering;
        let request = self
            .content_requests
            .active
            .take()
            .expect("active render request");
        if let Err(error) = result {
            self.send_request_error(&request, &error);
            request.failed.store(true, Ordering::Relaxed);
        }
        let outcome = if request.failed.load(Ordering::Relaxed) {
            "error"
        } else if request.shown.load(Ordering::Relaxed) {
            "complete"
        } else {
            self.send_request_error(&request, "content renderer returned no view");
            "declined"
        };
        // Roots and errors cannot release the Desktop queue. Complete the
        // entire synchronous handler exactly once, including zero/many roots.
        #[derive(Serialize)]
        #[serde(tag = "type", rename = "render_done")]
        struct RenderDone {
            view: String,
            session_dir: Option<String>,
            render_request_id: String,
            outcome: &'static str,
        }
        self.send_ref(&RenderDone {
            view: request.view,
            session_dir: request.session,
            render_request_id: request.id,
            outcome,
        });
        Ok(())
    }

    pub(super) fn send_content_error(&self, view: &str, error: &str) {
        // Borrow the live route and diagnostic through the synchronous write.
        // Preserve the raw legacy field order, including optional ACK last.
        #[derive(Serialize)]
        #[serde(tag = "type", rename = "content_error")]
        struct ContentError<'a> {
            session_dir: Option<&'a str>,
            view: &'a str,
            error: &'a str,
            sequence: u64,
            source_revision: Option<u64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            content_render: Option<ContentRender<'a>>,
        }
        let content_render = self.content_render_metadata(view);
        if content_render.is_some() {
            self.record_content_output(view, true);
        }
        self.send_ref(&ContentError {
            content_render,
            error,
            sequence: self.sequence(view),
            session_dir: self.session.as_deref(),
            source_revision: self
                .content(view)
                .and_then(|content| content.source_revision),
            view,
        });
    }

    fn send_request_error(&self, request: &Request, error: &str) {
        // A rejected request reports its captured route, not the current one.
        #[derive(Serialize)]
        #[serde(tag = "type", rename = "content_error")]
        struct RequestError<'a> {
            view: &'a str,
            session_dir: Option<&'a str>,
            sequence: u64,
            source_revision: Option<u64>,
            error: &'a str,
            content_render: ContentRender<'a>,
        }
        self.send_ref(&RequestError {
            content_render: ContentRender {
                request_id: Some(&request.id),
            },
            error,
            sequence: request.sequence,
            session_dir: request.session.as_deref(),
            source_revision: request.revision,
            view: &request.view,
        });
    }
}

#[cfg(test)]
mod tests;
