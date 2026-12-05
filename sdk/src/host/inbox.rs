//! Ordered stdin admission. Permits survive dequeue until the handler finishes,
//! so a blocked HTTP/action handler cannot drain the pipe into unbounded Values.
use std::io::{self, BufRead, Read};
use std::sync::{Arc, Condvar, Mutex, mpsc};

use serde_json::Value;

const FRAMES: usize = 128;
const BYTES: usize = 32 * 1024 * 1024;
const FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
struct State {
    frames: usize,
    bytes: usize,
}

struct Budget {
    state: Mutex<State>,
    ready: Condvar,
    frames: usize,
    bytes: usize,
}

struct Permit {
    budget: Arc<Budget>,
    bytes: usize,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.budget.state.lock().unwrap();
        state.frames -= 1;
        state.bytes -= self.bytes;
        self.budget.ready.notify_all();
    }
}

pub(super) struct Incoming {
    pub value: Value,
    _permit: Permit,
}

impl Incoming {
    pub fn take(&mut self) -> Value {
        self.value.take()
    }
}

impl Budget {
    fn new(frames: usize, bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State::default()),
            ready: Condvar::new(),
            frames,
            bytes,
        })
    }

    fn acquire(self: &Arc<Self>, bytes: usize) -> Permit {
        assert!(bytes <= self.bytes);
        let mut state = self.state.lock().unwrap();
        while state.frames >= self.frames || state.bytes > self.bytes - bytes {
            state = self.ready.wait(state).unwrap();
        }
        state.frames += 1;
        state.bytes += bytes;
        Permit {
            budget: self.clone(),
            bytes,
        }
    }
}

/// One bounded frame may be read ahead of admitted messages. No parser or
/// unbounded `lines()` allocation runs before its encoded-byte reservation.
fn frame<T>(
    reader: &mut impl BufRead,
    limit: usize,
    decode: impl FnOnce(&[u8]) -> T,
) -> io::Result<Option<T>> {
    let mut line = loop {
        let buffered = match reader.fill_buf() {
            Ok(buffered) => buffered,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if buffered.is_empty() {
            return Ok(None);
        }
        // Most control frames already fit in the reader's buffer. Decode
        // directly there and allocate a line buffer only across chunks.
        let prefix = &buffered[..buffered.len().min(limit + 1)];
        if let Some(end) = memchr::memchr(b'\n', prefix)
            && end < limit
        {
            let decoded = decode(&prefix[..=end]);
            reader.consume(end + 1);
            return Ok(Some(decoded));
        }
        break prefix.to_vec();
    };
    reader.consume(line.len());
    reader
        .take((limit + 1 - line.len()) as u64)
        .read_until(b'\n', &mut line)?;
    if line.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "extension input frame exceeds 16 MiB",
        ));
    }
    Ok(Some(decode(&line)))
}

pub(super) fn start() -> mpsc::Receiver<Incoming> {
    let (sender, inbox) = mpsc::sync_channel(FRAMES);
    std::thread::spawn(move || {
        let budget = Budget::new(FRAMES, BYTES);
        let mut stdin = std::io::stdin().lock();
        loop {
            let (decoded, permit) = match frame(&mut stdin, FRAME_BYTES, |line| {
                let permit = budget.acquire(line.len());
                (serde_json::from_slice(line), permit)
            }) {
                Ok(Some(decoded)) => decoded,
                Ok(None) => break,
                Err(error) => {
                    eprintln!("extension: {error}");
                    break;
                }
            };
            match decoded {
                Ok(value) => {
                    if sender
                        .send(Incoming {
                            value,
                            _permit: permit,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(error) => eprintln!("extension: bad message: {error}"),
            }
        }
    });
    inbox
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_slow_handler_retains_admission_and_resumes_in_order() {
        let budget = Budget::new(2, 6);
        let first = budget.acquire(3);
        let second = budget.acquire(3);
        let (tx, rx) = mpsc::channel();
        let producer = std::thread::spawn({
            let budget = budget.clone();
            move || {
                let permit = budget.acquire(3);
                tx.send((3, permit)).unwrap();
                let permit = budget.acquire(3);
                tx.send((4, permit)).unwrap();
            }
        });
        assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
        assert_eq!(budget.state.lock().unwrap().bytes, 6);
        drop(first);
        let (number, third) = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(number, 3);
        assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
        drop(second);
        let (number, fourth) = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(number, 4);
        drop((third, fourth));
        producer.join().unwrap();
        assert_eq!(budget.state.lock().unwrap().bytes, 0);
        assert_eq!(budget.state.lock().unwrap().frames, 0);
    }

    #[test]
    fn input_consumption_stops_at_frame_limit() {
        let bytes = b"123456789\nnext\n";
        let mut reader = io::Cursor::new(bytes);
        assert!(frame(&mut reader, 4, <[u8]>::to_vec).is_err());
        assert_eq!(reader.position(), 5);
        let mut reader = io::Cursor::new(b"{}\n[]\n");
        assert_eq!(
            frame(&mut reader, 3, <[u8]>::to_vec).unwrap().unwrap(),
            b"{}\n"
        );
        assert_eq!(
            frame(&mut reader, 3, <[u8]>::to_vec).unwrap().unwrap(),
            b"[]\n"
        );
        assert!(frame(&mut reader, 3, <[u8]>::to_vec).unwrap().is_none());
    }
    #[test]
    fn complete_frames_borrow_input_and_partial_frames_keep_their_limit() {
        let input = b"{}\n[]\n";
        let mut reader = io::Cursor::new(input);
        let first = frame(&mut reader, 3, |line| (line.as_ptr(), line.to_vec()))
            .unwrap()
            .unwrap();
        assert_eq!(first, (input.as_ptr(), b"{}\n".to_vec()));
        assert_eq!(reader.position(), 3);

        for capacity in 1..=4 {
            let mut reader = io::BufReader::with_capacity(capacity, &b"{}\r\n[]\nlast"[..]);
            assert_eq!(
                frame(&mut reader, 4, <[u8]>::to_vec).unwrap().unwrap(),
                b"{}\r\n"
            );
            assert_eq!(
                frame(&mut reader, 3, <[u8]>::to_vec).unwrap().unwrap(),
                b"[]\n"
            );
            assert_eq!(
                frame(&mut reader, 4, <[u8]>::to_vec).unwrap().unwrap(),
                b"last"
            );
            assert!(
                frame(&mut reader, 4, |_| panic!("EOF must not decode"))
                    .unwrap()
                    .is_none()
            );
        }
        let mut reader = io::Cursor::new(b"{}\r\n[]\n");
        assert!(
            frame(&mut reader, 3, |_| panic!(
                "oversized frames must not decode"
            ))
            .is_err()
        );
        assert_eq!(reader.position(), 4);
    }
}
