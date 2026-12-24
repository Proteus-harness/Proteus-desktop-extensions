import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { readFile } from 'node:fs/promises';
import { once } from 'node:events';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import { checkedSvg, MAX_SOURCE, MAX_SVG, renderDiagram } from '../worker.mjs';
import { materializeSvg, prepareRenderTheme, resolveVariables, themeVariables } from '../svg-theme.mjs';
import { parse, render } from '../vendor/pele/pele.mjs';

const theme = {
  foreground: '#e8e8ed', background: '#11131a', muted: '#8b8d98',
  border: '#424454', accent: '#8aabff', danger: '#ff7e88',
  surface: '#242633', surface_alt: '#303344',
  font_family: 'Inter, sans-serif', font_family_mono: 'monospace',
};
const flowchart = 'flowchart LR\n A[Привет] --> B[Мир]';

test('theme keeps the palette order and snapshots original fields once', () => {
  const fields = ['foreground', 'background', 'muted', 'border', 'accent', 'danger', 'surface',
    'surface_alt', 'font_family', 'font_family_mono'];
  const reads = [];
  const getters = Object.fromEntries(fields.map(field => [
    field, { get() { reads.push(field); return theme[field]; } },
  ]));
  const prepared = prepareRenderTheme(Object.defineProperties({}, getters));
  assert.equal(prepared.fontFamily, theme.font_family);
  assert.equal(prepared.fontFamilyMono, theme.font_family_mono);
  assert.equal(
    prepared.materialize('<svg fill="var(--pele-surface-alt)" stroke="var(--pele-fg)"/>'),
    '<svg fill="#303344" stroke="#e8e8ed"/>',
  );
  assert.deepEqual(reads, fields);
  assert.deepEqual([...themeVariables(theme)], [
    ['--pele-fg', theme.foreground], ['--pele-bg', theme.background],
    ['--pele-muted', theme.muted], ['--pele-border', theme.border],
    ['--pele-accent', theme.accent], ['--pele-critical', theme.danger],
    ['--pele-surface', theme.surface], ['--pele-surface-alt', theme.surface_alt],
    ['--pele-line', theme.foreground],
    ['--pele-series-1', theme.accent], ['--pele-series-2', theme.muted],
    ['--pele-series-3', theme.danger], ['--pele-series-4', theme.border],
    ['--pele-series-5', theme.accent], ['--pele-series-6', theme.muted],
    ['--pele-series-7', theme.danger], ['--pele-series-8', theme.border],
    ['--pele-font', theme.font_family], ['--pele-font-mono', theme.font_family_mono],
  ]);
  assert.throws(
    () => prepareRenderTheme({ ...theme, foreground: null, background: null }),
    /theme\.foreground must be #rrggbb or #rrggbbaa/,
  );
});

test('an installed font outside the safe spelling keeps Mermaid visible', () => {
  for (const [field, family, fallback] of [
    ['font_family', 'M+ 1p', 'sans-serif'],
    ['font_family_mono', 'M+ 1m', 'monospace'],
  ]) {
    const result = renderDiagram({ source: flowchart, theme: { ...theme, [field]: family } });
    const expected = renderDiagram({ source: flowchart, theme: { ...theme, [field]: fallback } });
    assert.deepEqual(result, expected);
    assert.doesNotMatch(result.svg, /M\+ 1[pm]/);
  }
  assert.throws(() => renderDiagram({ source: flowchart, theme: { ...theme, font_family: {} } }),
    /invalid theme\.font_family/);
});

test('Gantt X seconds and x milliseconds produce the same time geometry', () => {
  const seconds = render('gantt\n dateFormat X\n axisFormat %Y\n A :1700000000,1700003600');
  const millis = render('gantt\n dateFormat x\n axisFormat %Y\n A :1700000000000,1700003600000');
  assert.equal(seconds.svg, millis.svg);
  assert.match(seconds.svg, /2023/);
  assert.doesNotMatch(seconds.svg, /1970/);
});

test('Gantt exclusions do not move deadlines written in the declared date format', () => {
  const chart = (format, start, end, inclusive) => [
    'gantt', ` dateFormat ${format}`, ' axisFormat %m-%d', ' todayMarker off',
    ...(inclusive ? [' inclusiveEndDates'] : []), ' excludes weekends',
    ` Deadline :deadline,${start},${end}`, ' Next :next,after deadline,1d',
    ` Duration :duration,${start},3d`,
  ].join('\n');
  for (const inclusive of [false, true]) {
    const iso = chart('YYYY-MM-DD', '2027-01-08', '2027-01-11', inclusive);
    const expected = renderDiagram({ source: iso, theme });
    for (const [format, start, end] of [
      ['DD/MM/YYYY', '08/01/2027', '11/01/2027'],
      ['MM/DD/YYYY', '01/08/2027', '01/11/2027'],
    ]) {
      const source = chart(format, start, end, inclusive);
      const tasks = parse(source).getTasks(new Date(2027, 0, 1));
      const byId = id => tasks.find(task => task.id === id);
      const deadline = +new Date(2027, 0, inclusive ? 12 : 11);
      assert.equal(+byId('deadline').endTime, deadline);
      assert.equal(+byId('next').startTime, deadline);
      assert.equal(+byId('duration').endTime, +new Date(2027, 0, 13));
      assert.deepEqual(renderDiagram({ source, theme }), expected);
    }
  }
});

test('Gantt waits for every known reference before scheduling a dependent bar', () => {
  const headers = ['gantt', ' dateFormat YYYY-MM-DD', ' axisFormat %m-%d', ' todayMarker off'];
  const render = rows => renderDiagram({ source: [...headers, ...rows].join('\n'), theme }).svg;
  const bounds = (svg, id) => {
    const m = svg.match(new RegExp('<g class="pele-task" data-id="' + id
      + '"><rect x="([0-9.]+)" y="[0-9.]+" width="([0-9.]+)"'));
    assert.ok(m, 'missing bar for ' + id);
    return [Number(m[1]), Number(m[1]) + Number(m[2])];
  };
  const after = render([' Early :early,2026-01-01,1d', ' Deploy :deploy,after early late,1d', ' Late :late,2026-01-10,2d']);
  assert.ok(Math.abs(bounds(after, 'deploy')[0] - bounds(after, 'late')[1]) < 0.02);
  const until = render([' Late :late,2026-01-20,1d', ' Prep :prep,2026-01-01,until late early', ' Early :early,2026-01-10,2d']);
  assert.ok(Math.abs(bounds(until, 'prep')[1] - bounds(until, 'early')[0]) < 0.02);
  const cyclic = render([' Anchor :anchor,2026-01-01,1d', ' A :a,after anchor b,1d', ' B :b,after a,1d']);
  assert.match(cyclic, /class="pele-task pele-unscheduled" data-id="a"/);
  assert.match(cyclic, /class="pele-task pele-unscheduled" data-id="b"/);
});

test('Gantt resolves after and until with Unicode task IDs', () => {
  const headers = ['gantt', ' dateFormat YYYY-MM-DD', ' axisFormat %m-%d', ' todayMarker off'];
  const diagram = (one, two) => [...headers,
    ` Early :${one},2026-01-05,1d`,
    ` Late :${two},2026-01-08,2d`,
    ` Deploy :deploy,after ${one} ${two},1d`,
    ` Prep :prep,2026-01-01,until ${two} ${one}`,
  ].join('\n');
  const geometry = source => {
    const { svg } = renderDiagram({ source, theme });
    return ['deploy', 'prep'].map(id => {
      const rect = svg.match(new RegExp('<g class="pele-task" data-id="' + id
        + '"><rect x="([0-9.]+)" y="[0-9.]+" width="([0-9.]+)"'));
      assert.ok(rect, 'missing bar for ' + id);
      return rect.slice(1);
    });
  };
  const expected = geometry(diagram('early', 'late'));
  for (const [one, two] of [['ранний', 'поздний'], ['stage-этап', 'готово'], ['cafe\u0301', '完成']]) {
    assert.deepEqual(geometry(diagram(one, two)), expected);
  }
});

test('Sankey accepts complete numeric values, not numeric prefixes', () => {
  const diagram = value => renderDiagram({
    source: ['sankey-beta', `Intake,Reviewed,${value}`, 'Reviewed,Filed,3'].join('\n'),
    theme,
  });
  for (const bad of ['"1,250"', '1 250', '1e', '24 kg', '0x20', '500 cases', '12.5.4']) {
    assert.throws(() => diagram(bad), /Expecting a number/);
  }
  for (const [valid, canonical] of [['".5"', '0.5'], ['"  +5.  "', '5'], ['1.25e3', '1250']]) {
    assert.deepEqual(diagram(valid), diagram(canonical));
  }
  assert.notDeepEqual(diagram('1250'), diagram('1'));
});

test('Sankey zero flows preserve nodes without adding ribbons or cycles', () => {
  const chart = rows => renderDiagram({ source: ['sankey-beta', ...rows].join('\n'), theme });
  const positive = chart(['Accepted,Released,5']);
  assert.deepEqual(chart(['Accepted,Released,5', 'Released,Accepted,0']), positive);
  const zeroDAG = chart(['Accepted,Released,5', 'Released,Returned,0']).svg;
  assert.doesNotMatch(zeroDAG, /data-id="Released-&gt;Returned"/);
  assert.match(zeroDAG, /class="pele-sankey-node" data-id="Returned"/);
  const zeroOnly = chart(['Accepted,Released,0', 'Released,Returned,0']).svg;
  assert.doesNotMatch(zeroOnly, /class="pele-sankey-link"|NaN|Infinity/);
  for (const label of ['Accepted', 'Released', 'Returned']) {
    assert.ok(zeroOnly.includes('class="pele-sankey-node" data-id="' + label + '"'));
  }
  const tiny = chart(['Accepted,Released,0.001']).svg;
  assert.match(tiny, /class="pele-sankey-link"/);
  assert.throws(() => chart(['Accepted,Released,5', 'Released,Accepted,1', 'Accepted,Returned,0']),
    /cycle|circular/i);
});

test('class diagrams parse hyphenated properties in style and classDef', () => {
  const draw = (...rows) => renderDiagram({ source: ['classDiagram', ...rows].join('\n'), theme }).svg;
  assert.match(draw('class A', 'style A stroke-width:4px,stroke:#333'), /stroke-width:4px/);
  assert.match(draw('class A', 'classDef heavy stroke-width:3px,stroke:#333', 'cssClass "A" heavy'),
    /stroke-width:3px/);
  assert.match(draw('class A', 'classDef default stroke-width:3px,stroke:#333'), /stroke-width:3px/);
  const mixed = draw('class A', 'class B', 'classDef large,alternate font-size:24px',
    'cssClass "A" large', 'cssClass "B" alternate', 'A --> B');
  assert.match(mixed, /font-size[^0-9]*24(?:px)?/);
  for (const property of ['-font:10', 'stroke-:2px', 'stroke--width:2px']) {
    assert.throws(() => draw('class A', 'style A ' + property));
  }
});

test('class diagram direct styles win over classes independent of declaration order', () => {
  const draw = (...rows) => renderDiagram({ source: ['classDiagram', ...rows].join('\n'), theme });
  const direct = 'style A fill:#ff0000', tag = 'cssClass "A" marked';
  const definition = 'classDef marked fill:#0000ff,stroke:#00ff00';
  const expected = draw('class A', direct, definition, tag);
  assert.match(expected.svg, /style="[^"]*fill:#ff0000;stroke:#00ff00/);
  assert.deepEqual(draw('class A', direct, tag, definition), expected);
  const fallback = 'classDef default fill:#0000ff,stroke:#00ff00';
  assert.deepEqual(draw('class A', direct, fallback), draw(fallback, 'class A', direct));
  const combined = draw('class A', 'class B', direct, 'cssClass "A,B" marked',
    definition, 'classDef marked fill:#0099ff').svg;
  assert.match(combined, /data-id="A"[^>]*><rect[^>]*style="[^"]*fill:#ff0000;stroke:#00ff00/);
  assert.match(combined, /data-id="B"[^>]*><rect[^>]*style="[^"]*fill:#0099ff;stroke:#00ff00/);
});

test('positive pie slices retain geometry below one percent', () => {
  const { svg } = render('pie\n "Large":999\n "Small":1');
  assert.equal((svg.match(/class="pele-slice"/g) ?? []).length, 2);
  assert.match(svg, /class="pele-slice" data-id="Small" d="M[^\"]+"/);
});

test('sequence boxes keep functional colors separate from titles with parentheses', () => {
  const chart = box => ['sequenceDiagram', ` box ${box}`, ' participant A',
    ' participant B', ' end', ' A->>B: Go'].join('\n');
  for (const fill of ['rgba(33, 66, 99, 0.5)', 'hsl(210, 50%, 40%)']) {
    const source = chart(`${fill} Team (API) (v2)`);
    const boxes = parse(source).boxes;
    assert.equal(boxes[0].name, 'Team (API) (v2)');
    assert.equal(boxes[0].fill, fill);
    assert.deepEqual(boxes[0].actorKeys, ['A', 'B']);
    const diagram = renderDiagram({ source, theme });
    assert.match(diagram.svg, /Team \(API\) \(v2\)/);
    assert.ok(diagram.svg.includes(`style="fill:${fill}"`));
  }
  const plain = parse(chart('blue Team (API)')).boxes[0];
  assert.equal(plain.name, 'Team (API)');
  assert.equal(plain.fill, 'blue');
  const malformed = parse(chart('rgb(invalid) Team (API)')).boxes[0];
  assert.equal(malformed.fill, 'transparent');
  assert.equal(malformed.name, 'rgb(invalid) Team (API)');
});

test('sequence autonumber preserves explicit zero start and zero step', () => {
  const { svg } = render('sequenceDiagram\n autonumber 0 0\n A->>B: First\n B->>A: Second');
  assert.equal((svg.match(/>0<\/text>/g) ?? []).length, 2);
});

test('treemap numeric separators are fully consumed', () => {
  const model = parse('treemap-beta\n "A":1_000\n "B":1000\n "C":1,000');
  assert.deepEqual(model.roots.map(item => item.value), [1000, 1000, 1000]);
  assert.throws(() => render('treemap-beta\n "Bad":1.2.3'));
});

test('flowchart with Cyrillic produces theme-materialized self-contained SVG', () => {
  const result = renderDiagram({ source: flowchart, theme });
  assert.ok(result.width > 0 && result.height > 0);
  assert.match(result.svg, /Привет/);
  assert.match(result.svg, /Мир/);
  assert.match(result.svg, /fill="#e8e8ed"/);
  assert.match(result.svg, /fill="#242633"/);
  assert.match(result.svg, /stroke="#424454"/);
  assert.match(result.svg, /rx="4px"/);
  assert.match(result.svg, /font-size="16px"/);
  assert.doesNotMatch(result.svg, /var\(|currentColor|--_fg|foreignObject|<script/);
});

test('repeated theme aliases do not rewalk their scope for every diagram primitive', () => {
  const prepared = prepareRenderTheme(theme);
  const source = 'flowchart LR\n' + Array.from({ length: 96 }, (_, i) =>
    `node${i}[Шаг ${i}] --> node${i + 1}`).join('\n');
  const raw = render(source, { fontFamily: prepared.fontFamily, maxWidth: 640 }).svg;
  let reads = 0;
  let actual;
  const get = Map.prototype.get;
  Map.prototype.get = function (key) {
    if (typeof key === 'string' && key.startsWith('--')) reads++;
    return get.call(this, key);
  };
  try {
    actual = prepared.materialize(raw);
  } finally {
    Map.prototype.get = get;
  }
  assert.match(actual, /Шаг 95/);
  assert.match(actual, /stroke="#424454"/);
  assert.doesNotMatch(actual, /var\(/);
  assert.ok(reads <= 100, `96 edges triggered ${reads} theme variable lookups`);
  console.log(`96 edges: ${reads} theme variable lookups`);
});

test('sequence diagrams preserve actors and messages', () => {
  const result = renderDiagram({ source: 'sequenceDiagram\n Аня->>Борис: Привет\n Борис-->>Аня: Готово', theme });
  assert.match(result.svg, /pele-sequence/);
  assert.match(result.svg, /Готово/);
  assert.ok(result.width <= 4096 && result.height <= 4096);
});

test('unsupported source and absent host theme report errors', () => {
  assert.throws(() => renderDiagram({ source: 'not-a-diagram Привет', theme }));
  assert.throws(() => renderDiagram({ source: flowchart }), /theme is required/);
  assert.throws(() => renderDiagram({ source: flowchart, theme: { ...theme, foreground: 'red;url(file)' } }), /foreground/);
});

test('nested fallbacks and variable cycles are handled without changing labels', () => {
  const variables = new Map([['--a', 'var(--b, var(--c, #123456))']]);
  assert.equal(resolveVariables('fill:var(--a)', variables), 'fill:#123456');
  assert.throws(() => resolveVariables('var(--a)', new Map([['--a', 'var(--a)']])), /cyclic/);
  const input = '<svg style="--_fg:var(--pele-fg,#000);color:var(--_fg)" fill="var(--_fg)"><g style="--local:#ffee00;color:var(--local)"><path fill="currentColor"/><text>var(--_fg)</text></g><path fill="currentColor"/></svg>';
  const result = materializeSvg(input, theme);
  assert.match(result, /<path fill="#ffee00"\/>/);
  assert.match(result, /<text>var\(--_fg\)<\/text>/);
  assert.match(result, /<\/g><path fill="#e8e8ed"\/>/);
  assert.doesNotMatch(result, /--local:|--_fg:/);
});

test('source and UTF-8 SVG output have explicit byte limits', () => {
  assert.throws(() => renderDiagram({ source: 'x'.repeat(MAX_SOURCE + 1), theme }), /source exceeds/);
  assert.throws(() => checkedSvg('Ж'.repeat(MAX_SVG / 2 + 1)), /output exceeds/);
  const source = 'flowchart TB\n' + Array.from({ length: 502 }, (_, index) => `N${index}-->N${index + 1}`).join('\n');
  assert.throws(() => renderDiagram({ source, theme }), /edge|limit/i);
});

test('a nested variable override does not mutate siblings or inherited definitions', () => {
  const source = '<svg style="--tone:#123456"><g><path fill="var(--tone)"/>'
    + '<g style="--tone:#abcdef"><path fill="var(--tone)"/></g>'
    + '<path fill="var(--tone)"/></g><path fill="var(--tone)"/></svg>';
  const result = materializeSvg(source, theme);
  const fills = [...result.matchAll(/<path fill="(#[a-f0-9]+)"/g)].map(match => match[1]);
  assert.deepEqual(fills, ['#123456', '#abcdef', '#123456', '#123456']);
});

test('scope restoration is local to the tag, even after rendering fails', () => {
  const renderer = prepareRenderTheme(theme);
  const input = '<svg style="--tone:#123456">'
    + '<g style="--tone:#222222;--tone:#343434"><g><path fill="var(--tone)"/></g>'
    + '<path style="--tone:#abcdef" fill="var(--tone)"/><path fill="var(--tone)"/></g>'
    + '<path fill="var(--tone)"/><path fill="var(--missing, var(--pele-fg))"/></svg>';
  const expected = '<svg><g><g><path fill="#343434"/></g><path fill="#abcdef"/>'
    + '<path fill="#343434"/></g><path fill="#123456"/><path fill="#e8e8ed"/></svg>';
  assert.equal(renderer.materialize(input), expected);
  assert.throws(
    () => renderer.materialize('<svg style="--pele-fg:#fff444"><path fill="var(--missing)"/></svg>'),
    /unresolved SVG variable --missing/,
  );
  assert.equal(renderer.materialize(input), expected);
  assert.equal(renderer.materialize('<svg><path fill="var(--pele-fg)"/></svg>'),
    '<svg><path fill="#e8e8ed"/></svg>');
});


test('style materialization keeps forward aliases, declaration order and geometry overrides', () => {
  const input = '<svg style="fill:var(--paint);font:16px sans-serif;color:var(--paint);--paint:#102030">'
    + '<rect style="rx:var(--round);ry:2;--round:3;rx:4" fill="currentColor" rx="1"/></svg>';
  assert.equal(
    materializeSvg(input, theme),
    '<svg style="fill:#102030;color:#102030" font-size="16px"><rect fill="#102030" rx="4" ry="2"/></svg>',
  );
});

test('aliases for currentColor inherit the parent color in presentation attributes', () => {
  const source = '<svg color="#123456">'
    + '<g style="--tone:CurrentColor;color:var(--tone)"><path fill="currentColor"/>'
    + '<text>currentColor var(--tone)</text></g>'
    + '<g color="var(--absent,currentColor)"><path stroke="currentColor"/></g>'
    + '<g style="color:var(--pele-accent)"><path stroke="currentColor"/></g></svg>';
  const expected = '<svg color="#123456">'
    + '<g style="color:#123456"><path fill="#123456"/>'
    + '<text>currentColor var(--tone)</text></g>'
    + '<g color="#123456"><path stroke="#123456"/></g>'
    + '<g style="color:#8aabff"><path stroke="#8aabff"/></g></svg>';
  assert.equal(materializeSvg(source, theme), expected);
  assert.equal(prepareRenderTheme(theme).materialize(source), expected);
});

test('aliased currentColor follows each tag and does not survive a scope or diagram', () => {
  const prepared = prepareRenderTheme(theme);
  const scoped = '<svg style="--paint:currentColor">'
    + '<g color="#abcdef"><path fill="var(--paint)"/></g>'
    + '<g color="#123456"><path fill="var(--paint)"/></g>'
    + '<g style="--paint:#112233"><path fill="var(--paint)"/></g>'
    + '<path fill="var(--paint)"/></svg>';
  assert.equal(prepared.materialize(scoped), '<svg>'
    + '<g color="#abcdef"><path fill="#abcdef"/></g>'
    + '<g color="#123456"><path fill="#123456"/></g>'
    + '<g><path fill="#112233"/></g>'
    + '<path fill="#e8e8ed"/></svg>');
  assert.throws(() => prepared.materialize('<svg fill="var(--paint)"/>'), /unresolved SVG variable --paint/);
  assert.equal(prepared.materialize('<svg fill="var(--paint,#321abc)"/>'), '<svg fill="#321abc"/>');
});

test('literal attributes keep canonical escapes and normalize only the original characters', () => {
  const input = '<svg id="A&apos;&quot;&amp;&lt;&gt;&#39;&unknown;&amp;apos;<Ж"'
    + ' color="var(--pele-fg)"><path d="M 0 1 L2-3" data-label="a&&apos; &lt;x&gt;"'
    + ' fill="currentColor"/></svg>';
  assert.equal(
    materializeSvg(input, theme),
    '<svg id="A\'&quot;&amp;&lt;&gt;&amp;#39;&amp;unknown;&amp;apos;&lt;Ж"'
      + ' color="#e8e8ed"><path d="M 0 1 L2-3" data-label="a&amp;\' &lt;x&gt;"'
      + ' fill="#e8e8ed"/></svg>',
  );
});

test('one worker handles multiple wire requests and exits when its pipe closes', { timeout: 5000 }, async t => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('../worker.mjs', import.meta.url))], { stdio: ['pipe', 'pipe', 'pipe'] });
  t.after(() => { child.kill(); });
  let output = '';
  let errors = '';
  child.stdout.setEncoding('utf8').on('data', chunk => { output += chunk; });
  child.stderr.setEncoding('utf8').on('data', chunk => { errors += chunk; });
  const exited = once(child, 'exit');
  const diagrams = [
    { source: flowchart, theme },
    { source: 'sequenceDiagram\n A->>B: done', theme },
  ];
  child.stdin.end([...diagrams, { source: 'unsupported', theme }]
    .map(request => JSON.stringify(request)).join('\n') + '\n');
  assert.equal((await exited)[0], 0);
  const replies = output.trim().split('\n').map(line => JSON.parse(line));
  assert.equal(replies.length, 3);
  assert.deepEqual(replies.slice(0, 2), diagrams.map(request => ({ ok: true, ...renderDiagram(request) })));
  assert.equal(replies[2].ok, false);
  assert.equal(errors, '');
});

test('a large fragmented request preserves UTF-8 without a second full frame buffer', { timeout: 5000 }, async t => {
  const request = { source: `flowchart LR\n %% ${'x'.repeat(35_000)}\n A[Компáс 🧭] --> B[Готово]`, theme };
  const expected = { ok: true, ...renderDiagram(request) };
  const frame = Buffer.from(JSON.stringify(request) + '\n');
  const directory = await mkdtemp(join(tmpdir(), 'proteus-mermaid-fragments-'));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const wire = join(directory, 'request');
  const preload = join(directory, 'split.mjs');
  await writeFile(wire, frame);
  // Drive the real CLI with deterministic pipe-read boundaries, including
  // every interior byte of the four-byte label. Observe only full-byte buffers.
  await writeFile(preload, `
    import { readFileSync } from 'node:fs';
    const frame = readFileSync(${JSON.stringify(wire)});
    const label = frame.indexOf(Buffer.from('🧭'));
    Object.defineProperty(process, 'stdin', { value: {
      async *[Symbol.asyncIterator]() {
        for (let cut = 1; cut <= 3; cut++) {
          yield frame.subarray(0, label + cut);
          yield frame.subarray(label + cut);
        }
        // Also cover a final fragment that fits spare capacity, and one where
        // the whole body arrives before its newline.
        for (const separateNewline of [false, true]) {
          yield frame.subarray(0, 20_000);
          yield frame.subarray(20_000, 26_000);
          if (separateNewline) {
            yield frame.subarray(26_000, -1);
            yield frame.subarray(-1);
          } else {
            yield frame.subarray(26_000);
          }
        }
      },
    } });
    const allocate = Buffer.alloc;
    let fullBuffers = 0;
    Buffer.alloc = function (size, ...args) {
      if (size === frame.length - 1) fullBuffers++;
      return allocate.call(Buffer, size, ...args);
    };
    process.on('exit', () => process.stderr.write(String(fullBuffers)));
  `);
  const child = spawn(process.execPath,
    ['--max-old-space-size=96', '--no-addons', '--import', preload,
      fileURLToPath(new URL('../worker.mjs', import.meta.url))],
    { stdio: ['ignore', 'pipe', 'pipe'] });
  t.after(() => { child.kill(); });
  let output = '';
  let allocations = '';
  child.stdout.setEncoding('utf8').on('data', chunk => { output += chunk; });
  child.stderr.setEncoding('utf8').on('data', chunk => { allocations += chunk; });
  assert.equal((await once(child, 'close'))[0], 0);
  assert.deepEqual(output.trim().split('\n').map(line => JSON.parse(line)),
    Array(5).fill(expected));
  assert.equal(allocations, '0',
    `${frame.length - 1} bytes per full frame, allocated ${allocations} extra full frames`);
});

test('fragmented requests reuse modest scratch and release it after a large frame', { timeout: 5000 }, async t => {
  const medium = { source: `flowchart LR\n %% ${'x'.repeat(23_000)}\n A[До 🧭] --> B[После]`, theme };
  const large = { source: 'sequenceDiagram\n A->>B: done', theme: { ...theme, ignored: 'x'.repeat(99_000) } };
  const directory = await mkdtemp(join(tmpdir(), 'proteus-mermaid-reuse-'));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const mediumPath = join(directory, 'medium');
  const largePath = join(directory, 'large');
  const preload = join(directory, 'split.mjs');
  await writeFile(mediumPath, JSON.stringify(medium) + '\n');
  await writeFile(largePath, JSON.stringify(large) + '\n');
  await writeFile(preload, `
    import { readFileSync } from 'node:fs';
    const medium = readFileSync(${JSON.stringify(mediumPath)});
    const large = readFileSync(${JSON.stringify(largePath)});
    Object.defineProperty(process, 'stdin', { value: {
      async *[Symbol.asyncIterator]() {
        for (const [frame, cut] of [
          ...Array(6).fill([medium, 12_000]),
          [large, 96_000],
          ...Array(6).fill([medium, 12_000]),
        ]) {
          yield frame.subarray(0, cut);
          yield frame.subarray(cut);
        }
      },
    } });
    const allocate = Buffer.alloc;
    let mediumAllocations = 0;
    let largeAllocations = 0;
    Buffer.alloc = function(size, ...args) {
      mediumAllocations += Number(size === 12_000);
      largeAllocations += Number(size === 96_000);
      return allocate.call(Buffer, size, ...args);
    };
    process.on('exit', () => process.stderr.write(JSON.stringify({ mediumAllocations, largeAllocations })));
  `);
  const child = spawn(process.execPath,
    ['--max-old-space-size=96', '--no-addons', '--import', preload,
      fileURLToPath(new URL('../worker.mjs', import.meta.url))],
    { stdio: ['ignore', 'pipe', 'pipe'] });
  t.after(() => { child.kill(); });
  let output = '';
  let allocations = '';
  child.stdout.setEncoding('utf8').on('data', chunk => { output += chunk; });
  child.stderr.setEncoding('utf8').on('data', chunk => { allocations += chunk; });
  assert.equal((await once(child, 'close'))[0], 0);
  const diagram = { ok: true, ...renderDiagram(medium) };
  assert.deepEqual(output.trim().split('\n').map(line => JSON.parse(line)), [
    ...Array(6).fill(diagram), { ok: true, ...renderDiagram(large) }, ...Array(6).fill(diagram),
  ]);
  assert.deepEqual(JSON.parse(allocations), { mediumAllocations: 2, largeAllocations: 1 });
});

test('wire errors keep whole Unicode characters at the diagnostic limit', { timeout: 5000 }, async t => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('../worker.mjs', import.meta.url))], { stdio: ['pipe', 'pipe', 'pipe'] });
  t.after(() => { child.kill(); });
  let output = '';
  let errors = '';
  child.stdout.setEncoding('utf8').on('data', chunk => { output += chunk; });
  child.stderr.setEncoding('utf8').on('data', chunk => { errors += chunk; });
  const closed = once(child, 'close');
  const badDate = n => ({ source: 'gantt\n dateFormat YYYY-MM-DD\n Review :review,' + 'Ж'.repeat(n) + '🦀,1d', theme });
  const valid = { source: flowchart, theme };
  child.stdin.end([badDate(285), badDate(286), valid].map(value => JSON.stringify(value)).join('\n') + '\n');
  assert.equal((await closed)[0], 0);
  const replies = output.trimEnd().split('\n').map(line => JSON.parse(line));
  assert.equal(replies.length, 3);
  assert.deepEqual(replies[0], { ok: false, error: 'Invalid date:' + 'Ж'.repeat(285) + '🦀' });
  assert.deepEqual(replies[1], { ok: false, error: 'Invalid date:' + 'Ж'.repeat(286) + '\ufffd' });
  assert.equal(replies[1].error.length, 300);
  assert.ok(replies[1].error.isWellFormed());
  assert.deepEqual(replies[2], { ok: true, ...renderDiagram(valid) });
  assert.equal(errors, '');
});

test('oversized unterminated wire input exits without growing a line buffer', { timeout: 5000 }, async t => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('../worker.mjs', import.meta.url))], { stdio: ['pipe', 'pipe', 'pipe'] });
  t.after(() => { child.kill(); });
  child.stdin.on('error', () => {});
  const exited = once(child, 'exit');
  child.stdin.end('x'.repeat(512 * 1024 + 1));
  assert.equal((await exited)[0], 1);
});

test('flowchart subgraph titles get a native outline from the host palette', () => {
  const source = [
    'flowchart TD', 'subgraph Outer [Outer group]', 'A[Start]',
    'subgraph Inner [Inner group]', 'B[Finish]', 'end', 'end', 'A --> B',
  ].join('\n');
  const outlines = svg => [...svg.matchAll(/stroke="([^"]+)" stroke-width="5" stroke-linejoin="round"/g)]
    .map(match => match[1]);
  const opaque = { ...theme, surface_alt: '#ff0000', background: '#0000ff' };
  const opaqueSvg = renderDiagram({ source, theme: opaque }).svg;
  assert.deepEqual(outlines(opaqueSvg), ['#bf0040']);
  assert.match(opaqueSvg, /Outer group/);
  assert.match(opaqueSvg, /Inner group/);
  const translucent = { ...opaque, surface_alt: '#ff000080' };
  assert.deepEqual(outlines(renderDiagram({ source, theme: translucent }).svg), ['#990066a0']);
  const transparent = { ...opaque, surface_alt: '#ff000000', background: '#0000ff00' };
  assert.deepEqual(outlines(renderDiagram({ source, theme: transparent }).svg), ['#00000000']);
});

test('repeated subgraph outlines blend each exact stroke once per diagram', () => {
  const source = ['flowchart TD'];
  for (let index = 0; index < 120; index++) {
    source.push(`subgraph Outer${index} [Outer ${index}]`, `A${index}[Start]`,
      `subgraph Inner${index} [Inner ${index}]`, `B${index}[Finish]`, 'end', 'end', `A${index} --> B${index}`);
  }
  const exec = RegExp.prototype.exec;
  let mixes = 0;
  RegExp.prototype.exec = function (input) {
    if (this.source.startsWith('^color-mix')) mixes++;
    return exec.call(this, input);
  };
  let green;
  let red;
  try {
    green = renderDiagram({ source: source.join('\n'),
      theme: { ...theme, surface_alt: '#00ff00', background: '#0000ff' } }).svg;
    red = renderDiagram({ source: source.join('\n'),
      theme: { ...theme, surface_alt: '#ff0000', background: '#0000ff' } }).svg;
  } finally {
    RegExp.prototype.exec = exec;
  }
  assert.equal([...green.matchAll(/stroke="#00bf40" stroke-width="5"/g)].length, 120);
  assert.equal([...red.matchAll(/stroke="#bf0040" stroke-width="5"/g)].length, 120);
  assert.equal(mixes, 2, 'one mix per materialized diagram, not per outline');
});

test('only the vendored outline presentation stroke is materialized', () => {
  const mix = 'color-mix(in srgb,var(--_a) 87.5%,var(--_bg))';
  const literal = 'color-mix(in srgb,#ff0000 87.5%,#0000ff)';
  const source = '<svg style="--_a:#ff0000;--_bg:#0000ff"><path stroke="' + mix + '" fill="' + mix
    + '"/><path stroke="' + literal + '"/><text>' + mix + '</text></svg>';
  const output = materializeSvg(source, theme);
  assert.match(output, /stroke="#df0020"/);
  assert.ok(output.includes('fill="' + literal + '"'));
  assert.ok(output.includes('stroke="' + literal + '"'));
  assert.ok(output.includes('<text>' + mix + '</text>'));
});

test('XY charts share an inferred ordinal axis across unequal series', () => {
  const short = ' line "short" [10, 40]';
  const long = ' line "long" [20, 70, 90, 35]';
  const positions = (svg, id, horizontal) => {
    const series = svg.match(new RegExp(`<g class="pele-series pele-line" data-id="${id}"[^>]*>(.*?)<\\/g>`));
    assert.ok(series);
    return [...series[1].matchAll(/<circle cx="([\d.]+)" cy="([\d.]+)"/g)]
      .map(point => Number(point[horizontal ? 2 : 1]));
  };
  for (const horizontal of [false, true]) {
    const header = horizontal ? 'xychart horizontal' : 'xychart';
    for (const plots of [[short, long], [long, short]]) {
      const source = [header, ...plots].join('\n');
      const chart = parse(source);
      assert.deepEqual(chart.xAxis, { type: 'linear', title: '', min: 1, max: 4 });
      assert.deepEqual(chart.plots.find(plot => plot.title === 'short').data,
        [['1', 10], ['2', 40]]);
      const { svg } = renderDiagram({ source, theme });
      const points = positions(svg, 'long', horizontal);
      assert.equal(points.length, 4);
      assert.deepEqual(positions(svg, 'short', horizontal), points.slice(0, 2));
    }
    const source = [header, ' x-axis time 10 --> 20', short, long].join('\n');
    const { svg } = renderDiagram({ source, theme });
    const points = positions(svg, 'long', horizontal);
    assert.equal(points.length, 4);
    assert.deepEqual(positions(svg, 'short', horizontal), [points[0], points[3]]);
  }
});

test('Pele releases use-case parser scratch after successful or refused input', async () => {
  const source = await readFile(new URL('../vendor/pele/pele.mjs', import.meta.url), 'utf8');
  const probe = '\nexport function scratch() { return [In.length, ct.length + gn.length + kn.length + Rd.length, mn !== undefined, Td !== undefined]; }\n';
  const isolated = await import(`data:text/javascript;base64,${Buffer.from(source + probe).toString('base64')}`);
  const empty = [0, 0, false, false];
  const usecase = 'usecase-beta\nactor Customer\n' + Array.from(
    { length: 30 }, (_, i) => `Customer --> Review${i}`,
  ).join('\n');
  const expected = render(usecase).svg;
  assert.equal(isolated.render(usecase).svg, expected);
  assert.deepEqual(isolated.scratch(), empty);
  for (const [invalid, error] of [
    [usecase + '\nactor "half typed name', /Error lexing usecase diagram/],
    ['usecase-beta\nactor Reviewer\nsystemBoundary Box\n  actor Item@{ wrongName }', /Error parsing usecase diagram/],
    ['usecase-beta\nactor Reviewer\nReviewer(Open file)', /declared as both actor and usecase/],
  ]) {
    assert.throws(() => isolated.render(invalid), error);
    assert.deepEqual(isolated.scratch(), empty);
  }
  assert.equal(isolated.render(flowchart).svg, render(flowchart).svg);
  assert.equal(isolated.render(usecase).svg, expected);
  assert.deepEqual(isolated.scratch(), empty);
});

test('class style statements may end with a semicolon at end of line', () => {
  const rows = ['classDiagram','class Animal','class Mineral',
    'classDef always fill:#f9f,stroke:#333,stroke-width:4px;',
    'cssClass "Animal,Mineral" always;', 'Animal --> Mineral'];
  const draw = source => renderDiagram({source, theme});
  const expected = draw(rows.map(s => s.replace(/;$/, '')).join('\n'));
  assert.deepEqual(draw(rows.join('\n')), expected);
  assert.deepEqual(draw(rows.join('\r\n')), expected);
  assert.match(expected.svg, /stroke-width:4px/);
  const eof = ['classDiagram', 'class One', 'style One stroke-width:3px;'];
  const clean = eof.join('\n').slice(0, -1);
  assert.deepEqual(draw(eof.join('\n')), draw(clean));
  assert.deepEqual(draw(eof.join('\n') + '  \n\n'), draw(clean));
  assert.throws(() => draw(['classDiagram', 'class A',
    'style A stroke-width:2px; style A stroke-width:3px'].join('\n')));
});

test("Kanban hard wrapping preserves complete graphemes", () => {
  const lines = (label, width) => {
    const source = ["---","config:","  kanban:","    sectionWidth: "+width,"---","kanban","  todo[To Do]","    item["+label+"]"].join("\n");
    return [...renderDiagram({source,theme}).svg.matchAll(/<text class="pele-label"[^>]*>(.*?)<\/text>/g)].map(m=>m[1]);
  };
  for(const [label, cluster, width] of [
    ["code👩🏾‍💻ready","👩🏾‍💻",90],["release🇺🇿today","🇺🇿",100],
    ["Приёмка👨‍👩‍👧‍👦готова","👨‍👩‍👧‍👦",110],["review👩‍🔬ready","👩‍🔬",100],
    ["status👍🏽done","👍🏽",100],
  ]) {
    const rows=lines(label,width);
    assert.equal(rows.join(""),label);
    assert.equal(rows.filter(row=>row.includes(cluster)).length,1);
  }
});

test("radar refuses a positional curve with a missing or extra axis value", () => {
  const draw = (...rows) => renderDiagram({source: ["radar-beta", ...rows].join("\n"), theme}).svg;
  const axes = "axis a,b,c", actual = "curve actual{2,3,4}";
  const correct = draw(axes, actual, "graticule polygon");
  assert.match(correct, /<polygon class="pele-curve" data-id="actual"/);
  assert.throws(() => draw(axes, actual, "curve incomplete{100,110}"), /Curve "incomplete" has 2 values for 3 axes/);
  assert.throws(() => draw(axes, actual, "curve incomplete{1,2,3,110}"), /Curve "incomplete" has 4 values for 3 axes/);
  assert.throws(() => draw("curve incomplete{1}"), /Curve "incomplete" has 1 values for 0 axes/);
  assert.equal(draw(axes, "curve actual{c:4,a:2,b:3}", "graticule polygon"), correct);
  assert.throws(() => draw(axes, "curve actual{a:2,b:3}"), /Missing entry for axis c/);
});
