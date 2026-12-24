// Pele's public theme tokens and private aliases are described in
// https://github.com/obsidianmd/pele/blob/main/src/svg/{theme,root}.ts.
// Resolve presentation attributes only: diagram labels must remain untouched.
const COLOR_VARIABLES = [
  ['foreground', '--pele-fg'], ['background', '--pele-bg'],
  ['muted', '--pele-muted'], ['border', '--pele-border'],
  ['accent', '--pele-accent'], ['danger', '--pele-critical'],
  ['surface', '--pele-surface'], ['surface_alt', '--pele-surface-alt'],
];
const PRESENTATION = new Set([
  'fill', 'stroke', 'color', 'font-family', 'font-weight', 'font-size',
  'rx', 'ry', 'stop-color', 'flood-color', 'lighting-color',
]);

function requireTheme(theme) {
  if (!theme || typeof theme !== 'object' || Array.isArray(theme)) {
    throw new Error('content.context.theme is required');
  }
}

export function themeVariables(theme) {
  requireTheme(theme);
  return buildThemeVariables(theme);
}

function buildThemeVariables(theme) {
  const variables = new Map();
  for (const [field, variable] of COLOR_VARIABLES) {
    if (typeof theme[field] !== 'string' || !/^#[\da-f]{6}(?:[\da-f]{2})?$/i.test(theme[field])) {
      throw new Error(`theme.${field} must be #rrggbb or #rrggbbaa`);
    }
    variables.set(variable, theme[field]);
  }
  variables.set('--pele-line', theme.foreground);
  const series = [theme.accent, theme.muted, theme.danger, theme.border];
  for (let index = 0; index < 8; index++) {
    variables.set(`--pele-series-${index + 1}`, series[index % series.length]);
  }
  for (const [field, token, fallback] of [
    ['font_family', 'font', 'sans-serif'], ['font_family_mono', 'font-mono', 'monospace'],
  ]) {
    const value = theme[field] ?? fallback;
    if (typeof value !== 'string' || !value || value.length > 200) {
      throw new Error(`invalid theme.${field}`);
    }
    // Desktop forwards installed family names. If one is outside the safe
    // SVG spelling, keep the diagram visible without serializing that value.
    const safe = /^[\p{L}\p{N} _.,'"-]+$/u.test(value) ? value : fallback;
    variables.set(`--pele-${token}`, safe);
  }
  return variables;
}

export function resolveVariables(value, variables, seen = undefined) {
  // A caller-provided history keeps the original immutable copying semantics.
  return expandVariables(value, variables, seen, seen === undefined);
}

function expandVariables(value, variables, seen, privateHistory) {
  if (seen !== undefined && seen.size > 32) throw new Error('SVG variable nesting exceeds 32');
  let result = '';
  let position = 0;
  for (;;) {
    const start = value.indexOf('var(', position);
    if (start < 0) return result + value.slice(position);
    result += value.slice(position, start);
    let depth = 1;
    let end = start + 4;
    let comma = -1;
    for (; end < value.length && depth; end++) {
      if (value[end] === '(') depth++;
      else if (value[end] === ')') depth--;
      else if (value[end] === ',' && depth === 1 && comma < 0) comma = end;
    }
    if (depth) throw new Error('unterminated SVG variable');
    const name = value.slice(start + 4, comma < 0 ? end - 1 : comma).trim();
    if (!/^--[\w-]+$/.test(name)) throw new Error('invalid SVG variable name');
    if (seen !== undefined && seen.has(name)) throw new Error('cyclic SVG variable');
    const raw = variables.get(name) ?? (comma < 0 ? undefined : value.slice(comma + 1, end - 1));
    if (raw === undefined) throw new Error(`unresolved SVG variable ${name}`);
    const text = raw.trim();
    // A top-level scalar has no nested reference to track.
    if (seen === undefined && typeof text === 'string' && text.indexOf('var(') < 0) {
      result += text;
    } else {
      const reuse = privateHistory && seen !== undefined;
      const trail = reuse ? seen : new Set(seen === undefined ? [name] : [...seen, name]);
      if (reuse) trail.add(name);
      try {
        result += expandVariables(text, variables, trail, privateHistory);
      } finally {
        if (reuse) trail.delete(name);
      }
    }
    position = end;
  }
}

const ATTRIBUTE_ENCODED = /&(quot|apos|amp|lt|gt);/g;
const DECODED_ATTRIBUTE_ENTITIES = { quot: '"', apos: "'", amp: '&', lt: '<', gt: '>' };
const decodedAttributeEntity = (_, name) => DECODED_ATTRIBUTE_ENTITIES[name];

function unescapeAttribute(value) {
  return value.replace(ATTRIBUTE_ENCODED, decodedAttributeEntity);
}

const ATTRIBUTE_SPECIALS = /[&"<>]/g;
const ATTRIBUTE_ENTITIES = { '&': '&amp;', '"': '&quot;', '<': '&lt;', '>': '&gt;' };
const attributeEntity = character => ATTRIBUTE_ENTITIES[character];

function escapeAttribute(value) {
  return value.replace(ATTRIBUTE_SPECIALS, attributeEntity);
}

function encodeAttribute(key, value) {
  return ` ${key}="${escapeAttribute(value)}"`;
}

// A literal attribute needs the same canonical spelling as decoding then
// escaping, but the four canonical entities are already in that spelling.
const LITERAL_ATTRIBUTE = /&apos;|&(?!quot;|amp;|lt;|gt;)|[<>"]/g;
const literalAttributeEntity = token => token === '&apos;' ? "'" : ATTRIBUTE_ENTITIES[token];

const NO_DECLARATIONS = Object.freeze([]);

/** Prepare the wire render from single, validated values, not caller-owned state. */
export function prepareRenderTheme(theme) {
  requireTheme(theme);
  const snapshot = Object.create(null);
  for (const [field] of COLOR_VARIABLES) snapshot[field] = theme[field];
  snapshot.font_family = theme.font_family;
  snapshot.font_family_mono = theme.font_family_mono;
  const variables = buildThemeVariables(snapshot);
  const color = variables.get('--pele-fg');
  return {
    fontFamily: variables.get('--pele-font'),
    fontFamilyMono: variables.get('--pele-font-mono'),
    materialize: svg => materializeWithTheme(svg, variables, color),
  };
}

/** Materialize scoped aliases, fonts and SVG2 CSS rx into native SVG attributes. */
export function materializeSvg(svg, theme) {
  return materializeWithTheme(svg, themeVariables(theme), theme.foreground);
}

// Pele emits this sRGB mix for the outline of a flowchart subgraph title.
// Native SVG paints need a concrete color; leave other CSS syntax untouched.
const PELE_STROKE_MIX = /^color-mix\(in srgb,\s*(#[\da-f]{6}(?:[\da-f]{2})?)\s+(\d+(?:\.\d{1,2})?)%,\s*(#[\da-f]{6}(?:[\da-f]{2})?)\s*\)$/i;

function materializeStroke(value) {
  const match = PELE_STROKE_MIX.exec(value);
  if (!match) return value;
  const [, left, percentage, right] = match;
  const weight = Math.round(Number(percentage) * 100);
  if (weight > 10_000) return value;
  const alpha = color => color.length === 7 ? 255 : Number.parseInt(color.slice(7), 16);
  const leftAlpha = weight * alpha(left);
  const rightAlpha = (10_000 - weight) * alpha(right);
  const combined = leftAlpha + rightAlpha;
  if (!combined) return '#00000000';
  const hex = byte => Math.round(byte).toString(16).padStart(2, '0');
  let result = '#';
  for (const index of [1, 3, 5]) {
    const l = Number.parseInt(left.slice(index, index + 2), 16);
    const r = Number.parseInt(right.slice(index, index + 2), 16);
    result += hex((l * leftAlpha + r * rightAlpha) / combined);
  }
  return combined === 2_550_000 ? result : result + hex(combined / 10_000);
}

function materializeWithTheme(svg, variables, color) {
  const stack = [color];
  // Only declarations change the local overlay. On close, unwind that
  // element's declarations without copying or mutating the inherited map.
  let overlay;
  let changes;
  let scopedVariables;
  // Many primitives share the same nested Pele color and font aliases.
  // Store only small successful expansions, before the tag's currentColor
  // substitution. This local cache never borrows variables from another scope.
  let expansions;
  const expand = (value, scope) => {
    if (!value.includes('var(')) return value;
    const cached = expansions?.get(value);
    if (cached !== undefined) return cached;
    const result = resolveVariables(value, scope);
    if (value.length <= 128 && result.length <= 256 && (expansions?.size ?? 0) < 32) {
      (expansions ??= new Map()).set(value, result);
    }
    return result;
  };
  // Every subgraph title can have the same concrete outline once its
  // scoped aliases are resolved. Cache just the last short stroke attribute;
  // neither another palette nor another materialization can reuse it.
  let outlineKey;
  let outlineAttribute;
  const materializeOutline = value => {
    if (value === outlineKey) return outlineAttribute;
    const attribute = encodeAttribute('stroke', materializeStroke(value));
    if (value.length <= 128) {
      outlineKey = value;
      outlineAttribute = attribute;
    }
    return attribute;
  };
  const restore = depth => {
    if (changes.at(-3) === depth) expansions = undefined;
    while (changes.at(-3) === depth) {
      const value = changes.pop();
      const key = changes.pop();
      changes.pop();
      if (value === undefined) overlay.delete(key);
      else overlay.set(key, value);
    }
  };
  return svg.replace(/<[^>]*>/g, tag => {
    if (/^<\//.test(tag)) {
      if (stack.length > 1) {
        stack.pop();
        if (changes?.length) restore(stack.length);
      }
      return tag;
    }
    if (/^<[!?]/.test(tag)) return tag;
    const depth = stack.length;
    const parentColor = stack.at(-1);
    // Interleave keys and values without allocating a tuple per attribute.
    const attributes = [];
    let inlineStyle;
    let inlineColor;
    for (const match of tag.matchAll(/([\w:-]+)="([^"]*)"/g)) {
      const key = match[1];
      const value = key === 'style' || PRESENTATION.has(key)
        ? unescapeAttribute(match[2]) : match[2];
      attributes.push(key, value);
      if (key === 'style') inlineStyle ??= value;
      else if (key === 'color') inlineColor ??= value;
    }
    let declaredColor;
    let properties;
    for (const declaration of inlineStyle ? inlineStyle.split(';') : NO_DECLARATIONS) {
      const separator = declaration.indexOf(':');
      if (separator < 0) continue;
      const key = declaration.slice(0, separator).trim();
      const value = declaration.slice(separator + 1).trim();
      if (key.startsWith('--')) {
        overlay ??= new Map();
        expansions = undefined;
        (changes ??= []).push(depth, key, overlay.get(key));
        overlay.set(key, value);
      } else {
        if (key === 'color') declaredColor ??= value;
        (properties ??= []).push(key, value);
      }
    }
    const scoped = overlay?.size
      ? (scopedVariables ??= { get: key => overlay.get(key) ?? variables.get(key) })
      : variables;
    let color = parentColor;
    declaredColor ??= inlineColor;
    if (declaredColor) {
      const resolvedColor = expand(declaredColor, scoped);
      // On the color property itself, currentColor means the inherited color.
      if (resolvedColor.toLowerCase() !== 'currentcolor') color = resolvedColor;
    }
    const resolve = value => expand(value, scoped).replace(/\bcurrentColor\b/gi, color);
    // Most tags have no emitted style. Only allocate output scratch for
    // declarations that actually survive alias resolution.
    let extra;
    let css;
    // Output can depend on a variable declared later in the same style.
    const declarations = properties ?? NO_DECLARATIONS;
    for (let index = 0; index < declarations.length; index += 2) {
      const key = declarations[index];
      const resolved = resolve(declarations[index + 1]);
      if (key === 'rx' || key === 'ry') (extra ??= new Map()).set(key, resolved);
      else if (key === 'font') {
        // resvg need not implement the CSS font shorthand to draw Pele labels.
        const size = resolved.match(/(?:^|\s)(\d+(?:\.\d+)?px)(?:\s|$)/)?.[1];
        if (size) (extra ??= new Map()).set('font-size', size);
      } else (css ??= []).push(`${key}:${resolved}`);
    }
    const output = [];
    for (let index = 0; index < attributes.length; index += 2) {
      const key = attributes[index];
      const value = attributes[index + 1];
      if (key === 'style') {
        if (css) output.push(encodeAttribute(key, css.join(';')));
      } else if (!extra?.has(key)) {
        if (PRESENTATION.has(key)) {
          const resolved = resolve(value);
          const peleOutline = key === 'stroke' && value.startsWith('color-mix(in srgb,var(--_a) ')
            && value.endsWith(',var(--_bg))');
          output.push(peleOutline ? materializeOutline(resolved) : encodeAttribute(key, resolved));
        } else {
          output.push(` ${key}="${value.replace(LITERAL_ATTRIBUTE, literalAttributeEntity)}"`);
        }
      }
    }
    if (extra) {
      for (const [key, value] of extra) output.push(encodeAttribute(key, value));
    }
    const name = tag.match(/^<([\w:-]+)/)?.[1];
    if (!name) throw new Error('invalid Pele SVG tag');
    const selfClosing = tag.endsWith('/>');
    if (selfClosing) {
      if (changes?.length) restore(depth);
    } else stack.push(color);
    return `<${name}${output.join('')}${selfClosing ? '/>' : '>'}`;
  });
}
