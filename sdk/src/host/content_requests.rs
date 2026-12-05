//! Optional protocol-4 request accounting. This does not opt a renderer into
//! intermediate source publication or change the source/clipboard contract.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) const FEATURE: &str = "surfaces.content.render_ack.v1";

#[derive(Default)]
pub(super) struct ContentRequests {
    pub(super) enabled: bool,
    pub(super) rendering: Option<String>,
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

    pub(super) fn content_render_metadata(&self, view: &str) -> Option<ContentRender<'_>> {
        (self.content_requests.enabled && self.surface(view) == Some(Surface::Content)).then(|| {
            ContentRender {
                request_id: self
                    .content_requests
                    .active
                    .as_ref()
                    .filter(|request| {
                        request.view == view
                            && self.content_requests.rendering.as_deref() == Some(view)
                    })
                    .map(|request| request.id.as_str()),
            }
        })
    }

    pub(super) fn record_content_output(&self, view: &str, failed: bool) {
        if self.content_requests.rendering.as_deref() == Some(view)
            && let Some(request) = &self.content_requests.active
            && request.view == view
        {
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
        let previous_rendering = self.content_requests.rendering.take();
        let result = guard(|| self.handle_message(extension, message));
        self.current_view = previous_view;
        self.content_requests.rendering = previous_rendering;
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

    fn send_request_error(&self, request: &Request, error: &str) {
        self.send_ref(&json!({"type":"content_error", "view":request.view,
            "session_dir":request.session, "sequence":request.sequence,
            "source_revision":request.revision, "error":error,
            "content_render":{"request_id":request.id}}));
    }
}

#[cfg(test)]
mod tests;
