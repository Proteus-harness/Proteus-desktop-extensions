// SPDX-License-Identifier: Apache-2.0
//! Internal ownership of a bounded one-shot worker, shared with bundled quota.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
};

pub(super) struct Slot(&'static AtomicUsize);

impl Slot {
    pub(super) fn claim(in_flight: &'static AtomicUsize, limit: usize) -> Option<Self> {
        in_flight
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                (used < limit).then_some(used + 1)
            })
            .ok()
            .map(|_| Self(in_flight))
    }

    pub(super) fn spawn<T: Send + 'static>(
        self,
        name: &str,
        cancelled: Option<Arc<AtomicBool>>,
        request: impl FnOnce() -> T + Send + 'static,
    ) -> io::Result<Receiver<T>> {
        let (sender, response) = mpsc::sync_channel(1);
        thread::Builder::new().name(name.into()).spawn(move || {
            let is_cancelled = || {
                cancelled
                    .as_ref()
                    .is_some_and(|flag| flag.load(Ordering::Acquire))
            };
            if is_cancelled() {
                return;
            }
            let result = request();
            // An independently polled request releases capacity before its
            // result can be observed. SDK requests hold it through delivery.
            let _slot = if cancelled.is_some() {
                Some(self)
            } else {
                drop(self);
                None
            };
            if !is_cancelled() {
                let _ = sender.send(result);
            }
        })?;
        Ok(response)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
