//! The source's viewport owns the raw SVG fence's preferred size. Explicit
//! json-render widgets keep their caller-supplied box independently of this.

const DEFAULT_WIDTH: f64 = 640.;
const DEFAULT_HEIGHT: f64 = 360.;

pub(super) fn dimensions(source: &str) -> (f64, f64) {
    let Some((width, height)) = intrinsic_size(source) else {
        return (DEFAULT_WIDTH, DEFAULT_HEIGHT);
    };
    let scale = 1_f64.min(640. / width).min(4096. / height);
    // The public Svg schema requires each side to be at least one logical
    // pixel, including tiny drawings and exceptionally narrow viewports.
    ((width * scale).max(1.), (height * scale).max(1.))
}

fn intrinsic_size(source: &str) -> Option<(f64, f64)> {
    if source.len() >= 16 * 1024 {
        // For a plain root tag, dimensions on descendants are irrelevant.
        // An unfamiliar prolog/root form retains the whole-source fallback.
        let candidate = plain_svg_opening_tag(source).unwrap_or(source);
        if !candidate.contains("viewBox")
            && !candidate.contains("width")
            && !candidate.contains("height")
        {
            return None;
        }
    }
    // Parsing only inspects this bounded source. It never opens references or
    // external entities. Native SVG validation/rendering remains with the host.
    #[cfg(test)]
    VIEWPORT_DOMS.set(VIEWPORT_DOMS.get() + 1);
    let document = roxmltree::Document::parse(source).ok()?;
    let root = document.root_element();
    if root.tag_name().name() != "svg" {
        return None;
    }
    let width_attr = root.attribute("width");
    let height_attr = root.attribute("height");
    let view_box_attr = root.attribute("viewBox");
    let width = width_attr.and_then(physical_length);
    let height = height_attr.and_then(physical_length);
    let size = match (width, height) {
        (Some(width), Some(height)) => (width, height),
        (width, height) => match view_box_attr.and_then(view_box) {
            Some((view_width, view_height)) => match (width, height) {
                (Some(width), None) => (width, width * (view_height / view_width)),
                (None, Some(height)) => (height * (view_width / view_height), height),
                _ => (view_width, view_height),
            },
            // Without a viewBox, fill an omitted side from the ordinary
            // fallback viewport. An explicit but unsupported dimension or
            // malformed viewBox retains the full legacy fallback.
            None if view_box_attr.is_none() && (width_attr.is_none() || height_attr.is_none()) => (
                width.unwrap_or(DEFAULT_WIDTH),
                height.unwrap_or(DEFAULT_HEIGHT),
            ),
            None => return None,
        },
    };
    [size.0, size.1]
        .into_iter()
        .all(|side| side.is_finite() && side > 0.)
        .then_some(size)
}

// This is only a negative proof for sizing, not validation. Stop at the
// first unquoted '>'; quoted '>' characters cannot end an opening tag.
fn plain_svg_opening_tag(source: &str) -> Option<&str> {
    let tag = source.trim_start().strip_prefix("<svg")?;
    match tag.as_bytes().first()? {
        b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>' => {}
        _ => return None,
    }
    let mut quote = None;
    for (index, byte) in tag.bytes().enumerate() {
        match (quote, byte) {
            (Some(open), close) if open == close => quote = None,
            (None, b'\'' | b'"') => quote = Some(byte),
            (None, b'>') => return Some(&tag[..index]),
            _ => {}
        }
    }
    None
}

fn view_box(value: &str) -> Option<(f64, f64)> {
    let mut values = value
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|part| !part.is_empty());
    let mut box_values = [0_f64; 4];
    for value in &mut box_values {
        *value = values.next()?.parse().ok()?;
    }
    (values.next().is_none()
        && box_values.into_iter().all(f64::is_finite)
        && box_values[2] > 0.
        && box_values[3] > 0.)
        .then_some((box_values[2], box_values[3]))
}

fn physical_length(value: &str) -> Option<f64> {
    let value = value.trim();
    let units = [
        ("px", 1.),
        ("in", 96.),
        ("cm", 96. / 2.54),
        ("mm", 96. / 25.4),
        ("pt", 96. / 72.),
        ("pc", 16.),
        ("q", 96. / 101.6),
    ];
    let (number, factor) = units
        .iter()
        .find_map(|(unit, factor)| {
            // CSS unit identifiers are ASCII case-insensitive. Borrow the
            // suffix and keep unrecognized lengths on the existing fallback.
            let (number, suffix) = value.split_at_checked(value.len().checked_sub(unit.len())?)?;
            suffix.eq_ignore_ascii_case(unit).then_some((number, *factor))
        })
        .unwrap_or((value, 1.));
    let length = number.trim().parse::<f64>().ok()? * factor;
    (length.is_finite() && length > 0.).then_some(length)
}

#[cfg(test)]
thread_local! {
    static VIEWPORT_DOMS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn large_css_sized_svg_uses_default_viewport_without_an_xml_tree() {
    let paths = r#"<path d="M 0 0 L 10 10" />"#.repeat(5000);
    let plain =
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" class="container">{paths}</svg>"#);
    VIEWPORT_DOMS.set(0);
    let widget = super::render_svg(&plain).unwrap();
    assert_eq!(widget["source"], plain);
    assert_eq!(widget["width"], 640.);
    assert_eq!(widget["height"], 360.);
    let trees = VIEWPORT_DOMS.get();
    eprintln!(
        "{}-byte SVG with no intrinsic viewport: {trees} viewport trees",
        plain.len()
    );
    assert_eq!(trees, 0);

    let sized = format!(r#"<svg viewBox="0 0 1000 250">{paths}</svg>"#);
    let widget = super::render_svg(&sized).unwrap();
    assert_eq!(widget["width"], 640.);
    assert_eq!(widget["height"], 160.);
    let measured = format!(r#"<svg width="6in" height="50">{paths}</svg>"#);
    let widget = super::render_svg(&measured).unwrap();
    assert_eq!(widget["width"], 576.);
    assert_eq!(widget["height"], 50.);
    assert_eq!(VIEWPORT_DOMS.get(), 2);
}

#[cfg(test)]
#[test]
fn descendant_viewports_do_not_build_a_tree_for_a_large_unsized_root() {
    let children = r#"<svg width="10" height="10" viewBox="0 0 10 10"/>"#.repeat(4000);
    let source =
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" data-label=">">{children}</svg>"#);
    VIEWPORT_DOMS.set(0);
    let widget = super::render_svg(&source).unwrap();
    assert_eq!(widget["source"], source);
    assert_eq!(widget["width"], 640.);
    assert_eq!(widget["height"], 360.);
    assert_eq!(
        VIEWPORT_DOMS.get(),
        0,
        "a descendant's dimensions aren't the root's"
    );

    let sized = format!(r#"<svg data-label=">" viewBox="0 0 1000 250">{children}</svg>"#);
    let widget = super::render_svg(&sized).unwrap();
    assert_eq!(widget["source"], sized);
    assert_eq!(widget["width"], 640.);
    assert_eq!(widget["height"], 160.);
    assert_eq!(
        VIEWPORT_DOMS.get(),
        1,
        "real root dimensions still use the parser"
    );
}

#[cfg(test)]
#[test]
fn svg_widget_viewport_resolves_css_units_independent_of_ascii_case() {
    for (unit, mixed, factor) in [
        ("px", "PX", 1.),
        ("in", "iN", 96.),
        ("cm", "CM", 96. / 2.54),
        ("mm", "mM", 96. / 25.4),
        ("pt", "Pt", 96. / 72.),
        ("pc", "PC", 16.),
        ("Q", "q", 96. / 101.6),
    ] {
        let canonical = format!(r#"<svg width="2{unit}" height="5pX"/>"#);
        let source = format!(r#"<svg width="2{mixed}" height="5pX"/>"#);
        for source in [canonical, source] {
            let root = super::render_svg(&source).unwrap();
            assert_eq!(root["source"], source);
            assert_eq!(root["width"], 2. * factor, "{unit}");
            assert_eq!(root["height"], 5., "{unit}");
        }
    }
    // Unsupported units still take the existing default/viewBox route.
    for length in ["10Em", "20%", "100K", "無"] {
        let source = format!(r#"<svg width="{length}" height="30pX" viewBox="0 0 20 10"/>"#);
        let root = super::render_svg(&source).unwrap();
        assert_eq!(root["width"], 60.);
        assert_eq!(root["height"], 30.);
    }
}

#[cfg(test)]
#[test]
fn raw_svg_keeps_one_explicit_viewport_side_with_or_without_a_view_box() {
    let paths = r#"<path d="M 0 0 L 10 10"/>"#.repeat(1024);
    for (attributes, expected) in [
        (r#"width="480""#, (480., 360.)),
        (r#"height="120""#, (640., 120.)),
        (r#"width="480" height="50%""#, (640., 360.)),
        (r#"width="480" viewBox="0 0 200 100""#, (480., 240.)),
        (r#"height="120" viewBox="0 0 200 100""#, (240., 120.)),
        (r#"width="50%" height="25%""#, (640., 360.)),
    ] {
        for content in ["", paths.as_str()] {
            let source = format!("<svg {attributes}>{content}</svg>");
            let widget = super::render_svg(&source).unwrap();
            assert_eq!(widget["source"], source);
            assert_eq!(
                (widget["width"].as_f64().unwrap(), widget["height"].as_f64().unwrap()),
                expected,
                "{attributes}; source bytes: {}", source.len(),
            );
        }
    }
}
