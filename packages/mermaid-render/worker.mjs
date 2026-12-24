import { StringDecoder } from 'node:string_decoder';
import { pathToFileURL } from 'node:url';
import { render, forgetTextWidths } from './vendor/pele/pele.mjs';
import { prepareRenderTheme } from './svg-theme.mjs';

const HAS_SOURCE_TEXT = /\S/;

export const MAX_SOURCE = 50_000;
export const MAX_SVG = 1024 * 1024;
const MAX_REQUEST = 512 * 1024;
const KEEP_REQUEST_SCRATCH = 64 * 1024;

export function checkedSvg(source) {
  // Each UTF-16 code unit contributes at most three UTF-8 bytes.
  if (typeof source === 'string' && source.length <= MAX_SVG / 3) return source;
  if (Buffer.byteLength(source, 'utf8') > MAX_SVG) throw new Error('SVG output exceeds 1 MiB');
  return source;
}

// The process and its package tests run this same renderer.
export function renderDiagram(request) {
  const source = request?.source;
  if (typeof source !== 'string' || !HAS_SOURCE_TEXT.test(source)) throw new Error('Mermaid source is empty');
  if (Buffer.byteLength(source, 'utf8') > MAX_SOURCE) throw new Error('Mermaid source exceeds 50,000 bytes');
  const prepared = prepareRenderTheme(request.theme);
  try {
    const result = render(source, {
      fontFamily: prepared.fontFamily,
      fontFamilyMono: prepared.fontFamilyMono,
      fontSize: 16,
      idPrefix: 'proteus-mermaid',
      responsive: false,
      maxWidth: 640,
      limit: MAX_SOURCE,
      outputLimit: 256_000,
      maxEdges: 500,
      links: false,
      images: false,
    });
    if (![result.width, result.height].every(value => Number.isFinite(value) && value > 0)) {
      throw new Error('invalid Mermaid dimensions');
    }
    const scale = Math.min(1, 640 / result.width, 4096 / result.height);
    return {
      svg: checkedSvg(prepared.materialize(result.svg)),
      width: Math.max(1, result.width * scale),
      height: Math.max(1, result.height * scale),
    };
  } finally {
    // Pele's process-global text cache must not retain labels of closed views.
    forgetTextWidths();
  }
}

function reply(line) {
  try {
    const result = renderDiagram(JSON.parse(line));
    process.stdout.write(`${JSON.stringify({ ok: true, ...result })}\n`);
  } catch (error) {
    // Never log source or a parser stack. The addressed content view gets the error.
    const message = error instanceof Error ? error.message : 'Mermaid rendering failed';
    // The wire limit can split a Unicode character; Rust rejects lone surrogates.
    const preview = message.slice(0, 300).toWellFormed();
    process.stdout.write(`${JSON.stringify({ ok: false, error: preview })}\n`);
  }
}

async function main() {
  if (Number(process.versions.node.split('.')[0]) < 20) throw new Error('Node.js >= 20 is required');
  let pending;
  let pendingLength = 0;
  function appendPending(chunk, start, end) {
    const nextLength = pendingLength + end - start;
    const capacity = pending?.length ?? 0;
    if (nextLength > capacity) {
      // Only an unfinished line needs a larger byte buffer.
      const ceiling = nextLength <= KEEP_REQUEST_SCRATCH ? KEEP_REQUEST_SCRATCH : MAX_REQUEST;
      const next = Buffer.alloc(Math.min(ceiling, Math.max(nextLength, capacity * 2)));
      if (pendingLength) pending.copy(next, 0, 0, pendingLength);
      pending = next;
    }
    chunk.copy(pending, pendingLength, start, end);
    pendingLength = nextLength;
  }
  for await (const chunk of process.stdin) {
    let start = 0;
    while (start < chunk.length) {
      const end = chunk.indexOf(10, start);
      if (end < 0) break;
      if (pendingLength + end - start > MAX_REQUEST) throw new Error('worker request is too large');
      if (pendingLength) {
        let line;
        if (pendingLength + end - start <= pending.length) {
          if (end !== start) appendPending(chunk, start, end);
          line = pending.toString('utf8', 0, pendingLength);
        } else {
          // The line is complete. Decode the last two slices without copying
          // either into a full new buffer, even if UTF-8 spans the boundary.
          const decoder = new StringDecoder('utf8');
          line = decoder.write(pending.subarray(0, pendingLength))
            + decoder.end(chunk.subarray(start, end));
        }
        // Reuse modest capacity for the next fragmented request. Large
        // reservations belong only to the frame that needed them.
        if (pending.length > KEEP_REQUEST_SCRATCH) pending = undefined;
        pendingLength = 0;
        reply(line);
      } else {
        reply(chunk.toString('utf8', start, end));
      }
      start = end + 1;
    }
    if (pendingLength + chunk.length - start > MAX_REQUEST) throw new Error('worker request is too large');
    if (start < chunk.length) appendPending(chunk, start, chunk.length);
  }
  if (pendingLength) throw new Error('worker request must end with a newline');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch(() => { process.exitCode = 1; });
}
