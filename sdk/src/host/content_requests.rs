//! Optional protocol-1 request accounting. This does not opt a renderer into
//! intermediate source publication or change the source/clipboard contract.

use super::*;
use std::sync::atomic::{AtomicU8, Ordering};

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
    output: AtomicU8,
}

const SHOWN: u8 = 1;
const FAILED: u8 = 2;

#[derive(Serialize)]
pub(super) struct ContentRender<'a> {
    request_id: Option<&'a str>,
}

fn token<'a>(message: &'a Value, field: &str) -> Result<&'a str> {
    message
        .opt_str(field)
        .filter(|value| {
            !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
        })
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

    pub(super) fn content_render_enabled(&self, view: &str) -> bool {
        self.content_requests.enabled && self.surface(view) == Some(Surface::Content)
    }

    pub(super) fn record_content_output(&self, view: &str, failed: bool) -> ContentRender<'_> {
        let request = self
            .content_requests
            .active
            .as_ref()
            .filter(|request| self.rendering_view() == Some(view) && request.view == view);
        if let Some(request) = request {
            // Failure takes precedence over any earlier or later view.
            let output = if failed { FAILED } else { SHOWN };
            request.output.fetch_max(output, Ordering::Relaxed);
        }
        ContentRender {
            request_id: request.map(|request| request.id.as_str()),
        }
    }

    pub(super) fn handle_content_request(
        &mut self,
        extension: &mut dyn Extension,
        mut message: Value,
    ) -> Result {
        // Capture before routing/content validation: a valid request envelope
        // still completes when its payload or context is invalid.
        token(&message, "render_request_id")?;
        // Only the acknowledgement layer consumes this field. Move the
        // already validated token into the request instead of cloning it.
        let id = take_text(&mut message, "render_request_id").expect("validated token");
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
            output: AtomicU8::new(0),
        });
        let addressed = self
            .callback
            .as_ref()
            .map(|callback| Callback::Addressed(Arc::clone(callback.view())));
        let result = self.with_callback(addressed, |host| {
            guard(|| host.handle_message(extension, "render", message))
        });
        let request = self
            .content_requests
            .active
            .take()
            .expect("active render request");
        let outcome = match (result, request.output.load(Ordering::Relaxed)) {
            (Err(error), _) => {
                self.send_request_error(&request, &error);
                "error"
            }
            (_, FAILED) => "error",
            (_, SHOWN) => "complete",
            _ => {
                self.send_request_error(&request, "content renderer returned no view");
                "declined"
            }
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

    pub(super) fn send_content_error(&self, view: &str, route: &ViewRoute, error: &str) {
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
        let content_render = self
            .content_requests
            .enabled
            .then(|| self.record_content_output(view, true));
        self.send_ref(&ContentError {
            content_render,
            error,
            sequence: route.sequence,
            session_dir: self.session.as_deref(),
            source_revision: route.source_revision(),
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

#[cfg(test)]
#[test]
fn negotiated_content_ack_adopts_the_decoded_request_id() {
    struct Track(usize);

    impl Extension for Track {
        fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
            self.0 = host.content_requests.active.as_ref().unwrap().id.as_ptr() as usize;
            host.show(view, ui::text("rendered"));
            Ok(())
        }
    }

    let mut host = Host::default();
    host.features.insert(FEATURE.into());
    host.enable_content_render_ack(&json!({"nonce":"fixture"})).unwrap();
    let mut frame = json!({"type":"render","context":"c","view":"v","surface":"content",
        "session_dir":"/chat","content":{"language":"markdown","source":"word","context":{},
        "source_revision":1},"render_request_id":"fixture-request-id"});
    let id = "decoded-request-id".to_owned();
    let allocation = id.as_ptr() as usize;
    frame["render_request_id"] = Value::String(id);
    let mut tracked = Track(0);
    host.handle(&mut tracked, frame).unwrap();
    let sent = host.sent.borrow();
    assert_eq!(sent.last().unwrap()["type"], "render_done");
    assert_eq!(sent.last().unwrap()["render_request_id"], "decoded-request-id");
    assert_eq!(sent.last().unwrap()["outcome"], "complete");
    assert_eq!(tracked.0, allocation, "a request-token copy was allocated");
}
