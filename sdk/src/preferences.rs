//! Read-only presentation values supplied by the owning Desktop window.

use crate::{Map, Result, Value, value::EncodedByteBudget};
use serde::Serializer as _;

pub(crate) const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Preferences {
    values: Map<String, Value>,
}

impl Preferences {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    pub fn from_values(values: Map<String, Value>) -> Result<Self> {
        check_bytes(&values)?;
        Ok(Self { values })
    }

    pub(crate) fn values(&self) -> &Map<String, Value> {
        &self.values
    }
}

fn budget() -> EncodedByteBudget {
    EncodedByteBudget::new(0, MAX_BYTES, "visual preferences exceed 64 KiB")
}

pub(crate) fn check_bytes(values: &impl serde::Serialize) -> Result {
    serde_json::to_writer(budget(), values)?;
    Ok(())
}

pub(crate) fn check_pending<'a>(
    values: impl Iterator<Item = (&'a str, Option<&'a Value>)>,
) -> Result {
    serde_json::Serializer::new(budget()).collect_seq(values)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    #[test]
    fn snapshots_are_read_only_and_encoded_byte_limit_handles_escaping() {
        let preferences =
            Preferences::from_values(Map::from_iter([("visibility".into(), json!("always"))]))
                .unwrap();
        assert_eq!(preferences.get("visibility"), Some(&json!("always")));
        assert_eq!(Preferences::default().get("visibility"), None);
        assert!(
            Preferences::from_values(Map::from_iter([(
                "text".into(),
                json!("\n".repeat(MAX_BYTES / 2))
            ),]))
            .is_err()
        );
        Preferences::from_values(Map::from_iter([("text".into(), json!("é".repeat(100)))]))
            .unwrap();
    }
}
