//! Read-only presentation values supplied by the owning Desktop window.

use crate::{Map, Result, Value, value::EncodedByteBudget};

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

fn budget(occupied: usize) -> EncodedByteBudget {
    EncodedByteBudget::new(occupied, MAX_BYTES, "visual preferences exceed 64 KiB")
}

pub(crate) fn check_bytes(values: &impl serde::Serialize) -> Result {
    serde_json::to_writer(budget(0), values)?;
    Ok(())
}

pub(crate) fn pending_entry_bytes(
    occupied: usize,
    key: &str,
    value: Option<&Value>,
) -> Result<usize> {
    let mut count = budget(occupied);
    serde_json::to_writer(&mut count, &(key, value))?;
    Ok(count.bytes() - occupied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    #[test]
    fn pending_tuple_sizes_match_original_list_budget() {
        use serde::Serializer as _;

        let values = [
            None,
            Some(Value::Null),
            Some(json!("э\\\"\n")),
            Some(json!([false, 7, {"first":1,"second":"🧪"}])),
            Some(json!("s".repeat(2048))),
        ];
        let keys = ["one", "chart\\\"\n", "ключ", "size", "big"];
        let input: Vec<_> = (0..32)
            .map(|i| {
                (
                    keys[(i * 3) % keys.len()],
                    values[i % values.len()].as_ref(),
                )
            })
            .collect();
        let old = |rows: &[(&str, Option<&Value>)]| {
            serde_json::Serializer::new(budget(0)).collect_seq(rows.iter().copied())
        };
        for left in 0..=input.len() {
            for right in left..=input.len() {
                let mut occupied = 2;
                for &(key, value) in &input[left..right] {
                    let size = pending_entry_bytes(occupied, key, value).unwrap();
                    assert_eq!(size, serde_json::to_vec(&(key, value)).unwrap().len());
                    occupied += size + 1;
                }
                for offset in [-2isize, -1, 0, 1, 2] {
                    let payload =
                        MAX_BYTES - occupied - serde_json::to_vec(&("last", "")).unwrap().len();
                    let padded = json!("x".repeat(payload.checked_add_signed(offset).unwrap()));
                    let mut rows = input[left..right].to_vec();
                    rows.push(("last", Some(&padded)));
                    let original = old(&rows).map_err(|error| error.to_string());
                    let updated = pending_entry_bytes(occupied, "last", Some(&padded))
                        .map(|size| {
                            assert_eq!(size + occupied, serde_json::to_vec(&rows).unwrap().len())
                        })
                        .map_err(|error| error.to_string());
                    assert_eq!(original, updated);
                    assert_eq!(updated.is_ok(), offset <= 0);
                }
            }
        }
    }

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
