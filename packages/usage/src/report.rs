use proteus_extension::{Value, ValueExt};

const RATES: [(&str, [f64; 4]); 5] = [
    ("gpt-6-astra", [10., 1., 12.5, 50.]),
    ("gpt-5.6-sol", [4., 0.4, 5., 20.]),
    ("gpt-5.6", [4., 0.4, 5., 20.]),
    ("gpt-5.6-terra", [2., 0.2, 2.5, 12.]),
    ("gpt-5.6-luna", [0.2, 0.02, 0.25, 1.2]),
];
pub const WINDOW: usize = 20;

// Only scalar aggregates survive each ledger read. Each reported request
// contributes one vote to the mean, irrespective of the size of its prompt.
#[derive(Default)]
pub struct Average {
    sum: f64,
    pub n: usize,
}

impl Average {
    fn add(&mut self, ratio: f64) {
        self.sum += ratio;
        self.n += 1;
    }

    pub fn percent(&self) -> String {
        if self.n == 0 {
            return "—".into();
        }
        rate(self.sum / self.n as f64)
    }
}

pub fn rate(ratio: f64) -> String {
    format!(
        "{} %",
        percent((ratio * 1000.).round() as u128, ratio > 0. && ratio < 1.)
    )
}

#[derive(Default)]
pub struct Totals {
    pub input: Option<i64>,
    pub output: Option<i64>,
    cache_input: u128,
    cache_hits: u128,
    cache_unmeasured: usize,
    pub mean: Average,
    pub recent: Average,
    pub last: Option<f64>,
    pub requests: usize,
    /// None until a request can be priced; a known zero is still shown.
    pub cost: Option<EstimatedCost>,
}

#[derive(Clone, Copy, Default)]
pub struct EstimatedCost {
    amount: f64,
    pub requests: usize,
}

impl EstimatedCost {
    pub fn display(self) -> String {
        money(self.amount)
    }
}

impl Totals {
    /// Authored example for the read-only preview, not a provider response.
    pub(super) fn example() -> Self {
        let row = |input: i64, output: i64, cached: i64| {
            proteus_extension::json!({
                "model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":input,"output_tokens":output,"cached_input_tokens":cached}
            })
        };
        summarize(&[row(2400, 180, 1200), row(3100, 90, 2400)])
    }

    pub(super) fn cache_coverage(&self) -> Option<(usize, usize)> {
        let measured = self.mean.n;
        (measured > 0 && self.cache_unmeasured > 0)
            .then_some((measured, measured + self.cache_unmeasured))
    }

    /// Numeric percentage only; each surface chooses its own unit spacing.
    pub fn cache_hit_percent(&self) -> Option<impl std::fmt::Display + use<>> {
        if self.cache_input == 0 {
            return None;
        }
        let tenths = (self.cache_hits * 1000 + self.cache_input / 2) / self.cache_input;
        let partial = self.cache_hits > 0 && self.cache_hits < self.cache_input;
        Some(percent(tenths, partial))
    }
}

fn percent(tenths: u128, partial: bool) -> impl std::fmt::Display {
    std::fmt::from_fn(move |f| match (tenths, partial) {
        (0, true) => f.write_str("<0,1"),
        (1000, true) => f.write_str(">99,9"),
        (n, _) if n % 10 == 0 => write!(f, "{}", n / 10),
        (n, _) => write!(f, "{},{}", n / 10, n % 10),
    })
}

fn add_count(total: &mut Option<i64>, count: Option<i64>) {
    if let Some(count) = count {
        *total = Some(total.unwrap_or(0).saturating_add(count));
    }
}

pub fn summarize(requests: &[Value]) -> Totals {
    let mut total = Totals {
        requests: requests.len(),
        ..Default::default()
    };
    for (index, request) in requests.iter().enumerate() {
        let usage = request.at("usage");
        let count = |field| usage.i64(field).filter(|count| *count >= 0);
        let (input, output) = (count("input_tokens"), count("output_tokens"));
        add_count(&mut total.input, input);
        add_count(&mut total.output, output);
        // Totals above stand on their own; both cache share and pricing need valid input.
        let raw_cached = count("cached_input_tokens");
        // Confirmed zero input cannot affect the weighted rate. Missing
        // input or an unusable cache counter on positive input can.
        match (input, raw_cached) {
            (Some(0), _) => {}
            (Some(input), Some(cached)) if cached <= input => {}
            _ => total.cache_unmeasured += 1,
        }
        let Some(input) = input else { continue };
        if let Some(cached) = raw_cached {
            if cached > input {
                continue;
            }
            total.cache_input += input as u128;
            total.cache_hits += cached as u128;
            if input > 0 {
                let ratio = cached as f64 / input as f64;
                total.mean.add(ratio);
                if requests.len() - index <= WINDOW {
                    total.recent.add(ratio);
                }
                if index + 1 == requests.len() {
                    total.last = Some(ratio);
                }
            }
        }
        let Some(output) = output else { continue };
        if let Some(cost) = price(
            request.at("model").str("model"),
            input,
            output,
            raw_cached.unwrap_or(0),
            || count("cache_creation_input_tokens").unwrap_or(0),
        ) {
            let estimate = total.cost.get_or_insert_with(EstimatedCost::default);
            estimate.amount += cost;
            estimate.requests += 1;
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

fn money(value: f64) -> String {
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

    fn percent(total: &Totals) -> Option<String> {
        total.cache_hit_percent().map(|n| n.to_string())
    }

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
        assert_eq!((total.input, total.output), (Some(1040), Some(10)));
        let estimate = total.cost.unwrap();
        assert_eq!(estimate.display(), "$0.0056");
        assert_eq!((estimate.requests, total.requests), (1, 4));
        assert_eq!(percent(&total).as_deref(), Some("60"));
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
        assert_eq!(percent(&total).as_deref(), Some("12,5"));
        assert_eq!(percent(&summarize(&requests[1..2])).as_deref(), Some("0"));
        assert_eq!(percent(&summarize(&requests[2..])), None);
    }

    #[test]
    fn rounding_does_not_turn_a_partial_cache_hit_into_an_exact_endpoint() {
        for (rows, expected) in [
            ([(200_000, 0), (200_000, 0)], "0"),
            ([(200_000, 128), (200_000, 0)], "<0,1"),
            ([(200_000, 200), (200_000, 0)], "0,1"),
            ([(200_000, 100_000), (200_000, 100_000)], "50"),
            ([(200_000, 199_872), (200_000, 200_000)], ">99,9"),
            ([(200_000, 200_000), (200_000, 200_000)], "100"),
        ] {
            let requests = rows.map(|(input, cached)| {
                json!({"usage":{"input_tokens":input,"output_tokens":1,"cached_input_tokens":cached}})
            });
            let total = summarize(&requests);
            assert_eq!(percent(&total).as_deref(), Some(expected));
        }
        let no_input = json!({"usage":{"input_tokens":0,"cached_input_tokens":0}});
        assert_eq!(percent(&summarize(&[no_input])), None);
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
