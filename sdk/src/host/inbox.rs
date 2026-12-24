//! Ordered stdin admission. Permits survive dequeue until the handler finishes,
//! so a blocked HTTP/action handler cannot drain the pipe into unbounded Values.
use std::io::{self, BufRead};

use std::sync::{Arc, Condvar, Mutex, mpsc};

use proteus_extension_line_frame as line_frame;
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

#[cfg(test)]
fn frame<T>(
    reader: &mut impl BufRead,
    limit: usize,
    decode: impl FnOnce(&[u8]) -> T,
) -> io::Result<Option<T>> {
    line_frame::read(
        reader,
        limit,
        false,
        "extension input frame exceeds 16 MiB",
        decode,
    )
}

const FRAME_REUSE_BYTES: usize = 64 * 1024;

/// One bounded frame may be read ahead of admitted messages. No parser or
/// unbounded `lines()` allocation runs before its encoded-byte reservation.
fn frame_with_buffer<T>(
    reader: &mut impl BufRead,
    buffer: &mut Vec<u8>,
    limit: usize,
    decode: impl FnOnce(&[u8]) -> T,
) -> io::Result<Option<T>> {
    line_frame::read_with_buffer(
        reader,
        buffer,
        FRAME_REUSE_BYTES,
        limit,
        false,
        "extension input frame exceeds 16 MiB",
        decode,
    )
}

pub(super) fn start() -> mpsc::Receiver<Incoming> {
    let (sender, inbox) = mpsc::sync_channel(FRAMES);
    std::thread::spawn(move || {
        let budget = Budget::new(FRAMES, BYTES);
        let mut stdin = std::io::stdin().lock();
        let mut buffer = Vec::new();
        loop {
            let (decoded, permit) =
                match frame_with_buffer(&mut stdin, &mut buffer, FRAME_BYTES, |line| {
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

pub(super) fn receive<T>(
    inbox: &mpsc::Receiver<T>,
    timeout: Option<std::time::Duration>,
) -> Result<T, mpsc::RecvTimeoutError> {
    match timeout {
        Some(wait) => inbox.recv_timeout(wait),
        None => inbox
            .recv()
            .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
    }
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

#[cfg(test)]
#[test]
fn split_frames_reuse_one_warm_buffer_and_release_larger_spikes() {
    use std::io::{BufReader, Cursor};

    let line = format!("{{\"source\":\"{}\"}}\n", "x".repeat(32 * 1024));
    let spike = format!("{{\"source\":\"{}\"}}\n", "y".repeat(96 * 1024));
    let mut input = line.repeat(32);
    input.push_str(&spike);
    input.push_str("{}\n");
    let mut reader = BufReader::with_capacity(4096, Cursor::new(input));
    let mut buffer = Vec::new();
    let mut reused = 0;
    for n in 0..32 {
        let before = (buffer.as_ptr(), buffer.capacity());
        let decoded = frame_with_buffer(&mut reader, &mut buffer, FRAME_BYTES, |line| {
            serde_json::from_slice::<Value>(line).unwrap()
        })
        .unwrap()
        .unwrap();
        assert_eq!(decoded["source"].as_str().unwrap().len(), 32 * 1024);
        if n > 0 && before == (buffer.as_ptr(), buffer.capacity()) && buffer.capacity() > 0 {
            reused += 1;
        }
        assert!(buffer.is_empty());
    }
    assert_eq!(
        reused, 31,
        "split input frames did not reuse their warm assembly storage"
    );
    assert!(buffer.capacity() <= FRAME_REUSE_BYTES);
    let large = frame_with_buffer(&mut reader, &mut buffer, FRAME_BYTES, <[u8]>::len)
        .unwrap()
        .unwrap();
    assert_eq!(large, spike.len());
    assert_eq!(
        buffer.capacity(),
        0,
        "large frame backing storage remained resident"
    );
    assert_eq!(
        frame_with_buffer(&mut reader, &mut buffer, FRAME_BYTES, <[u8]>::to_vec).unwrap(),
        Some(b"{}\n".to_vec())
    );
    assert_eq!(
        buffer.capacity(),
        0,
        "a small borrowed frame allocated scratch"
    );
    eprintln!("{reused} split frames reused the original assembly storage");
}
