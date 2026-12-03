//! Usage calculations moved out of the client; the pinned tariff table is kept.

use std::borrow::Cow;
use std::cmp::{Ordering, Reverse};

use indexmap::{IndexMap, IndexSet};
use proteus_extension::{Result, Value, ValueExt, bail};

pub use proteus_extension::exact;

const RATES: [(&str, [f64; 4]); 5] = [
    ("gpt-6-astra", [10., 1., 12.5, 50.]),
    ("gpt-5.6-sol", [4., 0.4, 5., 20.]),
    ("gpt-5.6", [4., 0.4, 5., 20.]),
    ("gpt-5.6-terra", [2., 0.2, 2.5, 12.]),
    ("gpt-5.6-luna", [0.2, 0.02, 0.25, 1.2]),
];
pub const PRICE_DATE: &str = "2026-09-10";
pub const PRICE_SOURCE: &str = "https://developers.openai.com/api/docs/pricing";

/// Label and tone of a request status.
pub fn status(status: &str) -> Option<(&'static str, &'static str)> {
    Some(match status {
        "completed" => ("Готово", "success"),
        "error" => ("Ошибка", "danger"),
        "canceled" => ("Отменён", "danger"),
        "timeout" => ("Таймаут", "danger"),
        "unfinished" => ("Нет результата", "warning"),
        _ => return None,
    })
}

pub fn finish(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "Stop" => "Остановка (Stop)",
        "ToolCalls" => "Вызов инструментов (ToolCalls)",
        "Length" => "Лимит длины (Length)",
        "ContentFilter" => "Фильтр контента (ContentFilter)",
        "Error" => "Ошибка (Error)",
        "Unknown" => "Неизвестно (Unknown)",
        _ => return None,
    })
}

/// Price in USD of a request's input and output; `long` marks the long-context tariff.
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub long: bool,
}

/// The price, or the reason the request is not priced.
pub fn price(request: &Value) -> std::result::Result<Price, &'static str> {
    let usage = request.at("usage");
    if usage.is_null() {
        return Err("Нет данных о токенах");
    }
    let model = request.at("model").str("model");
    let Some((_, rate)) = RATES.iter().find(|(name, _)| *name == model) else {
        return Err("Тариф не задан");
    };
    let input = usage.i64("input_tokens").unwrap_or(0);
    let cached = usage.i64("cached_input_tokens").unwrap_or(0);
    let written = usage.i64("cache_creation_input_tokens").unwrap_or(0);
    if cached + written > input {
        return Err("Некорректная разбивка токенов");
    }
    let fresh = input - cached - written;
    let long = input > 272000;
    let (input_factor, output_factor) = if long { (2., 1.5) } else { (1., 1.) };
    let input = (fresh as f64 * rate[0] + cached as f64 * rate[1] + written as f64 * rate[2])
        * input_factor
        / 1e6;
    let output = usage.i64("output_tokens").unwrap_or(0) as f64 * rate[3] * output_factor / 1e6;
    Ok(Price {
        input,
        output,
        long,
    })
}

pub fn cost(request: &Value) -> Option<f64> {
    price(request).ok().map(|price| price.input + price.output)
}

/// US dollars with two to six fraction digits.
pub fn money(value: f64) -> String {
    let mut text = format!("{value:.6}");
    let point = text.find('.').unwrap_or(text.len());
    while text.ends_with('0') && text.len() > point + 3 {
        text.pop();
    }
    format!("${text}")
}

fn model_parts(request: &Value) -> (&str, &str) {
    let model = request.at("model");
    (model.str("provider"), model.str("model"))
}

pub fn model_key(request: &Value) -> String {
    let mut key = String::new();
    write_model_key(&mut key, request);
    key
}

fn write_model_key(key: &mut String, request: &Value) {
    let (provider, name) = model_parts(request);
    key.clear();
    key.reserve(provider.len() + 1 + name.len());
    key.push_str(provider);
    key.push('/');
    key.push_str(name);
}

/// Compare the display key exactly, including aliases that contain slashes.
fn same_model_key(key: &str, (provider, name): (&str, &str)) -> bool {
    key.strip_prefix(provider)
        .and_then(|rest| rest.strip_prefix('/'))
        == Some(name)
}

/// Both pickers describe the unfiltered requests in first-seen order.
pub fn picker_options(requests: &[Value]) -> (IndexSet<&str>, Vec<String>) {
    let mut turns = IndexSet::new();
    let mut models: Vec<String> = Vec::new();
    for request in requests {
        let id = request.str("turn_id");
        if !id.is_empty() {
            turns.insert(id);
        }
        let parts = model_parts(request);
        if !models.iter().any(|key| same_model_key(key, parts)) {
            models.push(model_key(request));
        }
    }
    (turns, models)
}

pub fn duration(request: &Value) -> i64 {
    let start = request.i64("started_at_ms").unwrap_or(0);
    request
        .i64("finished_at_ms")
        .map(|end| (end - start).max(0))
        .unwrap_or(0)
}

pub fn seconds(request: &Value) -> String {
    if request.at("finished_at_ms").is_null() {
        return "—".to_owned();
    }
    format!("{:.1} с", duration(request) as f64 / 1000.).replace('.', ",")
}

/// Input plus output tokens; `None` when the provider reported nothing.
pub fn used(request: &Value) -> Option<i64> {
    let usage = request.at("usage");
    let reported = usage.as_object().is_some_and(|usage| !usage.is_empty());
    reported
        .then(|| usage.i64("input_tokens").unwrap_or(0) + usage.i64("output_tokens").unwrap_or(0))
}

pub fn scoped<'a>(snapshot: &'a Value, period: &str, model: Option<&str>) -> Vec<&'a Value> {
    let turn = match period {
        "all" => None,
        "latest" => match snapshot.opt_str("latest_turn_id") {
            Some(id) if !id.is_empty() => Some(id),
            _ => return Vec::new(),
        },
        turn => Some(turn),
    };
    snapshot
        .list("requests")
        .iter()
        .filter(|request| turn.is_none_or(|id| request.opt_str("turn_id") == Some(id)))
        .filter(|request| model.is_none_or(|model| same_model_key(model, model_parts(request))))
        .collect()
}

/// Every whitespace-separated word occurs in the ids or the model.
fn matches(request: &Value, mut terms: std::str::SplitWhitespace<'_>) -> bool {
    let model = request.at("model");
    let fields = [
        request.str("exchange_id"),
        request.str("turn_id"),
        model.str("provider"),
        model.str("model"),
    ];
    if fields.iter().all(|field| {
        field
            .bytes()
            .all(|byte| byte.is_ascii() && !byte.is_ascii_uppercase())
    }) {
        // Search terms are split on whitespace and cannot span a joining space.
        // Already-lowercase ASCII fields need neither a join nor Unicode casing.
        return terms.all(|term| fields.iter().any(|field| field.contains(term)));
    }
    let haystack = fields.join(" ").to_lowercase();
    terms.all(|term| haystack.contains(term))
}

pub struct RequestPage<'s, 'a> {
    pub rows: Cow<'s, [&'a Value]>,
    pub total: usize,
    pub pages: i64,
}

fn page_bounds(total: usize, page: &mut i64, size: usize) -> (usize, usize, i64) {
    let pages = total.div_ceil(size).max(1) as i64;
    *page = (*page).min(pages - 1);
    let start = (*page).max(0) as usize * size;
    (start, start.saturating_add(size).min(total), pages)
}

pub fn filtered_page<'s, 'a>(
    requests: &'s [&'a Value],
    status: &str,
    query: &str,
    order: &str,
    page: &mut i64,
    size: usize,
) -> Result<RequestPage<'s, 'a>> {
    let blank_query = query.trim().is_empty();
    if order == "oldest" && status == "all" && blank_query {
        let total = requests.len();
        let (start, end, pages) = page_bounds(total, page, size);
        return Ok(RequestPage {
            rows: Cow::Borrowed(&requests[start..end]),
            total,
            pages,
        });
    }
    let mut lowered = None;
    let eligible = requests
        .iter()
        .copied()
        .enumerate()
        .filter(|&(_, request)| status != "problems" || request.str("status") != "completed")
        .filter(|&(_, request)| status != "missing" || request.at("usage").is_null())
        .filter(|&(_, request)| {
            // The unfiltered page does not need to assemble any search text.
            blank_query || {
                let query = lowered.get_or_insert_with(|| query.to_lowercase());
                matches(request, query.split_whitespace())
            }
        });
    let key: fn(&Value) -> Option<f64> = match order {
        "oldest" => {
            let limit = usize::try_from((*page).max(0))
                .unwrap_or(usize::MAX)
                .saturating_add(1)
                .saturating_mul(size);
            let mut eligible = eligible;
            let mut rows = Vec::new();
            let mut total = 0;
            // Reuse the last page until the requested one arrives. If it
            // does not, this is already the page we will clamp to.
            for (_, request) in eligible.by_ref().take(limit) {
                if rows.len() == size {
                    rows.clear();
                }
                rows.push(request);
                total += 1;
            }
            total += eligible.count();
            let (_, _, pages) = page_bounds(total, page, size);
            return Ok(RequestPage {
                rows: Cow::Owned(rows),
                total,
                pages,
            });
        }
        "newest" => |request| request.f64("started_at_ms"),
        "longest" => |request| {
            request
                .at("finished_at_ms")
                .as_f64()
                .map(|_| duration(request) as f64)
        },
        "tokens" => |request| used(request).map(|tokens| tokens as f64),
        "cost" => cost,
        other => bail!("'{other}'"),
    };
    // Compute each metric once. The input position supplies the same tie
    // breaker as a stable sort while we select and sort just one page.
    let mut ranked = Vec::with_capacity(if status == "all" && blank_query {
        requests.len()
    } else {
        0
    });
    ranked.extend(eligible.map(|(position, request)| (key(request), position)));
    let total = ranked.len();
    let (start, end, pages) = page_bounds(total, page, size);
    let compare = |(a, ai): &(Option<f64>, usize), (b, bi): &(Option<f64>, usize)| {
        (match (a, b) {
            (Some(a), Some(b)) => b.total_cmp(a),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| ai.cmp(bi))
    };
    if start != 0 {
        ranked.select_nth_unstable_by(start, compare);
    }
    let tail = &mut ranked[start..];
    let width = end - start;
    if width < tail.len() {
        tail.select_nth_unstable_by(width, compare);
    }
    let shown = &mut tail[..width];
    shown.sort_unstable_by(compare);
    Ok(RequestPage {
        rows: Cow::Owned(shown.iter().map(|(_, index)| requests[*index]).collect()),
        total,
        pages,
    })
}

#[derive(Debug, Default)]
pub struct Totals {
    pub input: i64,
    pub output: i64,
    pub cached: Option<i64>,
    pub written: Option<i64>,
    pub reasoning: Option<i64>,
    pub requests: usize,
    pub reported: usize,
    pub cost: f64,
    pub priced: usize,
    pub auxiliary: usize,
    pub unfinished: usize,
    pub errors: usize,
}

impl Totals {
    /// Decode each row once, retaining the original accumulation order in both totals.
    fn add(&mut self, group: Option<&mut Self>, request: &Value, price: Option<f64>) {
        let auxiliary = usize::from(request.str("origin") == "auxiliary");
        let (unfinished, errors) = match request.str("status") {
            "unfinished" => (1, 0),
            "error" | "canceled" | "timeout" => (0, 1),
            _ => (0, 0),
        };
        let usage = request.at("usage");
        let counts = (!usage.is_null()).then(|| {
            let optional =
                |field: &str| (!usage.at(field).is_null()).then(|| usage.i64(field).unwrap_or(0));
            (
                usage.i64("input_tokens").unwrap_or(0),
                usage.i64("output_tokens").unwrap_or(0),
                optional("cached_input_tokens"),
                optional("cache_creation_input_tokens"),
                optional("reasoning_output_tokens"),
            )
        });
        for totals in std::iter::once(self).chain(group) {
            totals.requests += 1;
            totals.auxiliary += auxiliary;
            totals.unfinished += unfinished;
            totals.errors += errors;
            if let Some((input, output, cached, written, reasoning)) = counts {
                totals.reported += 1;
                totals.input += input;
                totals.output += output;
                let add_optional = |total: &mut Option<i64>, count: Option<i64>| {
                    if let Some(count) = count {
                        *total.get_or_insert(0) += count;
                    }
                };
                add_optional(&mut totals.cached, cached);
                add_optional(&mut totals.written, written);
                add_optional(&mut totals.reasoning, reasoning);
            }
            if let Some(price) = price {
                totals.priced += 1;
                totals.cost += price;
            }
        }
    }
}

/// Period totals and optional per-model totals in original request order.
pub fn summarize(requests: &[&Value], group_by_model: bool) -> (Totals, Vec<(String, Totals)>) {
    let mut total = Totals::default();
    // Insertion order is the tie-breaker when two models use the same number of tokens.
    let mut parts: IndexMap<String, Totals> = IndexMap::new();
    let mut key = String::new();
    for &request in requests {
        let price = cost(request);
        if group_by_model {
            // Reuse the scratch label. Only the first occurrence owns a key
            // in the table, including provider/name aliases with slashes.
            write_model_key(&mut key, request);
            let group = match parts.get_mut(key.as_str()) {
                Some(group) => group,
                None => parts.entry(key.as_str().to_owned()).or_default(),
            };
            total.add(Some(group), request, price);
        } else {
            total.add(None, request, price);
        }
    }
    let mut groups: Vec<_> = parts.into_iter().collect();
    groups.sort_by_key(|(_, part)| Reverse(part.input + part.output));
    (total, groups)
}
