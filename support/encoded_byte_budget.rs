// Count encoded bytes without allocating a copy. The callers own the
// admission thresholds, byte offsets and diagnostics for their domains.
pub(crate) struct EncodedByteBudget {
    bytes: usize,
    limit: usize,
    message: &'static str,
}

impl EncodedByteBudget {
    pub(crate) fn new(bytes: usize, limit: usize, message: &'static str) -> Self {
        Self {
            bytes,
            limit,
            message,
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    // Cached byte counts and freshly serialized chunks share the same admission rule.
    pub(crate) fn charge(&mut self, len: usize) -> Result<(), &'static str> {
        self.bytes = self
            .bytes
            .checked_add(len)
            .filter(|bytes| *bytes <= self.limit)
            .ok_or(self.message)?;
        Ok(())
    }
}

impl std::io::Write for EncodedByteBudget {
    fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
        self.charge(input.len()).map_err(std::io::Error::other)?;
        Ok(input.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
