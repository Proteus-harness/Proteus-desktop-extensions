// SPDX-License-Identifier: Apache-2.0
//! Bounded, borrowed-first framing for the SDK and the bundled Mermaid worker.
use std::io::{self, BufRead};

pub fn read<T>(
    reader: &mut impl BufRead,
    limit: usize,
    strict: bool,
    overflow: &'static str,
    decode: impl FnOnce(&[u8]) -> T,
) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Err(error) if !strict && error.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if available.is_empty() {
            return Ok((!strict && !line.is_empty()).then(|| decode(&line)));
        }
        let remaining = limit - line.len();
        let prefix = &available[..available.len().min(remaining.saturating_add(1))];
        let end = memchr::memchr(b'\n', prefix);
        let take = end.map_or(prefix.len(), |end| end + 1);
        if take > remaining {
            // SDK stdin consumes the size sentinel; the strict worker's
            // offending buffer is untouched before the pipe is retired.
            if !strict {
                reader.consume(take);
            }
            return Err(io::Error::new(io::ErrorKind::InvalidData, overflow));
        }
        if line.is_empty() && end.is_some() {
            let decoded = decode(&prefix[..take]);
            reader.consume(take);
            return Ok(Some(decoded));
        }
        line.extend_from_slice(&prefix[..take]);
        reader.consume(take);
        if end.is_some() {
            return Ok(Some(decode(&line)));
        }
    }
}
