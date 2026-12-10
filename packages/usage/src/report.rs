use proteus_extension::{Value, ValueExt};

const RATES: [(&str, [f64; 4]); 5] = [
    ("gpt-6-astra", [10., 1., 12.5, 50.]),
    ("gpt-5.6-sol", [4., 0.4, 5., 20.]),
    ("gpt-5.6", [4., 0.4, 5., 20.]),
    ("gpt-5.6-terra", [2., 0.2, 2.5, 12.]),
    ("gpt-5.6-luna", [0.2, 0.02, 0.25, 1.2]),
];
pub const PRICE_DATE: &str = "2026-09-10";

#[derive(Default)]
pub struct Totals {
    pub input: Option<i64>,
    pub output: Option<i64>,
    pub cached: Option<i64>,
    cache_input: u128,
    cache_hits: u128,
    pub cache_reported: usize,
    pub requests: usize,
    pub fully_reported: usize,
    pub cost: f64,
    pub priced: usize,
}

impl Totals {
    pub fn cache_hit_rate(&self) -> Option<String> {
        if self.cache_input == 0 {
            return None;
        }
        let tenths = (self.cache_hits * 1000 + self.cache_input / 2) / self.cache_input;
        // Keep exact endpoints distinct when a partial share rounds to them.
        if tenths == 0 && self.cache_hits > 0 {
            return Some("<0,1 %".into());
        }
        if tenths == 1000 && self.cache_hits < self.cache_input {
            return Some(">99,9 %".into());
        }
        let (whole, fraction) = (tenths / 10, tenths % 10);
        Some(if fraction == 0 {
            format!("{whole} %")
        } else {
            format!("{whole},{fraction} %")
        })
    }

    pub fn cache_hit_tokens(&self) -> i64 {
        i64::try_from(self.cache_hits).unwrap_or(i64::MAX)
    }
}

fn add_count(total: &mut Option<i64>, count: Option<i64>) {
    if let Some(count) = count {
        *total = Some(total.unwrap_or(0).saturating_add(count));
    }
}

pub fn summarize(requests: &[Value]) -> Totals {
    let mut total = Totals {
        requests: requests.len(),
        ..Totals::default()
    };
    for request in requests {
        let usage = request.at("usage");
        let count = |field| usage.i64(field).filter(|count| *count >= 0);
        let (input, output) = (count("input_tokens"), count("output_tokens"));
        if input.is_none() && output.is_none() {
            continue;
        }
        let raw_cached = count("cached_input_tokens");
        // Use the same display sample for the fallback count and the rate.
        let cached = raw_cached.filter(|cached| input.is_none_or(|input| *cached <= input));
        if let (Some(input), Some(cached)) = (input, cached) {
            total.cache_input += input as u128;
            total.cache_hits += cached as u128;
            total.cache_reported += 1;
        }
        add_count(&mut total.input, input);
        add_count(&mut total.output, output);
        add_count(&mut total.cached, cached);
        if let (Some(input), Some(output)) = (input, output) {
            total.fully_reported += 1;
            if let Some(cost) = price(
                request.at("model").str("model"),
                input,
                output,
                raw_cached.unwrap_or(0),
                || count("cache_creation_input_tokens").unwrap_or(0),
            ) {
                total.cost += cost;
                total.priced += 1;
            }
        }
    }
    total
}

fn price(
    model: &str,
    input: i64,
    output: i64,
    cached: i64,
    written: impl FnOnce() -> i64,
) -> Option<f64> {
    let (_, rate) = RATES.iter().find(|(name, _)| *name == model)?;
    // This field is only used for pricing. Unknown models still contribute
    // displayed token totals without examining their cache-write counter.
    let written = written();
    let fresh = input.checked_sub(cached)?.checked_sub(written)?;
    if fresh < 0 {
        return None;
    }
    let (input_factor, output_factor) = if input > 272_000 { (2., 1.5) } else { (1., 1.) };
    let input = (fresh as f64 * rate[0] + cached as f64 * rate[1] + written as f64 * rate[2])
        * input_factor
        / 1e6;
    let output = output as f64 * rate[3] * output_factor / 1e6;
    Some(input + output)
}

pub fn money(value: f64) -> String {
    let mut text = format!("${value:.6}");
    let point = text.find('.').unwrap_or(text.len());
    while text.ends_with('0') && text.len() > point + 3 {
        text.pop();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn summary_skips_missing_usage_and_unknown_cost_without_double_counting_cache() {
        let requests = json!([
            {"model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":1000,"output_tokens":10,
                "cached_input_tokens":600,"cache_creation_input_tokens":200}},
            {"model":{"model":"unknown"}, "usage":{"input_tokens":40}},
            {"model":{"model":"gpt-6-astra"}, "usage":null},
            {"model":{"model":"gpt-6-astra"}, "usage":{}}
        ]);
        let total = summarize(requests.as_array().unwrap());
        assert_eq!(
            (total.requests, total.fully_reported, total.priced),
            (4, 1, 1)
        );
        assert_eq!(
            (total.input, total.output, total.cached),
            (Some(1040), Some(10), Some(600))
        );
        assert_eq!(money(total.cost), "$0.0056");
        assert_eq!(total.cache_hit_rate().as_deref(), Some("60 %"));
        assert_eq!(total.cache_reported, 1);
    }

    #[test]
    fn hit_rate_is_weighted_and_only_uses_valid_reported_pairs() {
        let requests = json!([
            {"usage":{"input_tokens":1,"cached_input_tokens":1}},
            {"usage":{"input_tokens":7,"cached_input_tokens":0}},
            {"usage":{"input_tokens":500}},
            {"usage":{"output_tokens":10,"cached_input_tokens":4}},
            {"usage":{"input_tokens":1,"cached_input_tokens":2}}
        ]);
        let requests = requests.as_array().unwrap();
        let total = summarize(requests);
        assert_eq!(total.cache_hit_rate().as_deref(), Some("12,5 %"));
        assert_eq!(total.cache_hit_tokens(), 1);
        assert_eq!(total.cache_reported, 2);
        assert_eq!(
            summarize(&requests[1..2]).cache_hit_rate().as_deref(),
            Some("0 %")
        );
        assert_eq!(summarize(&requests[2..]).cache_hit_rate(), None);
    }

    #[test]
    fn rounding_does_not_turn_a_partial_cache_hit_into_an_exact_endpoint() {
        for (rows, expected) in [
            ([(200_000, 0), (200_000, 0)], "0 %"),
            ([(200_000, 128), (200_000, 0)], "<0,1 %"),
            ([(200_000, 200), (200_000, 0)], "0,1 %"),
            ([(200_000, 100_000), (200_000, 100_000)], "50 %"),
            ([(200_000, 199_872), (200_000, 200_000)], ">99,9 %"),
            ([(200_000, 200_000), (200_000, 200_000)], "100 %"),
        ] {
            let requests = rows.map(|(input, cached)| {
                json!({"usage":{"input_tokens":input,"output_tokens":1,"cached_input_tokens":cached}})
            });
            let total = summarize(&requests);
            assert_eq!(total.cache_hit_rate().as_deref(), Some(expected));
            assert_eq!(
                total.cache_hit_tokens(),
                rows.iter()
                    .map(|(_, cached)| i64::from(*cached))
                    .sum::<i64>()
            );
        }
        let no_input = json!({"usage":{"input_tokens":0,"cached_input_tokens":0}});
        assert_eq!(summarize(&[no_input]).cache_hit_rate(), None);
    }

    #[test]
    fn long_context_keeps_tariff_and_invalid_cache_has_no_price() {
        assert_eq!(
            money(price("gpt-6-astra", 300_000, 100, 0, || 0).unwrap()),
            "$6.0075"
        );
        assert_eq!(price("gpt-6-astra", 5, 1, 6, || 0), None);
        assert_eq!(price("gpt-6-astra", 5, 1, 4, || 2), None);
    }
}
