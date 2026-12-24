"""One ordered reader for extension wire-test output (not a runtime parser)."""

import json


def read_frames(stream, inbox, capture=None):
    """Publish exactly the valid object prefix, a read failure if any, then EOF."""
    try:
        for line in stream:
            if isinstance(line, bytes):
                line = line.decode("utf-8")
            frame = json.loads(line)
            if not isinstance(frame, dict):
                raise ValueError("expected a JSON object")
            if capture is not None:
                capture.append(frame)
            inbox.put(frame)
    except (OSError, ValueError) as error:
        inbox.put(error)
        return error
    finally:
        inbox.put(None)
