import { LEGION, SLOT, Tint, jitter, type Formation } from './formations';

const FONT = '"Legatus Rustica"';

/**
 * Turn a word into a formation of 5,120 soldiers. The text is drawn to a small canvas, then the
 * grid spacing is searched until almost exactly one legion fits inside the letters.
 *
 * `aspect` is the shape of the space on screen, used to choose how many lines to break into.
 */
export function spell(text: string, aspect: number): Formation {
  const lines = wrap(text.trim().replace(/\s+/g, ' ').toUpperCase(), aspect);
  const size = 220;
  const lead = size * 0.86;
  const canvas = document.createElement('canvas');
  const ctx = canvas.getContext('2d', { willReadFrequently: true })!;
  const font = `400 ${size}px ${FONT}, "Arial Black", Impact, sans-serif`;
  ctx.font = font;
  const width = Math.ceil(Math.max(...lines.map((l) => ctx.measureText(l).width)) + 40);
  const height = Math.ceil(lead * lines.length + size * 0.4);
  canvas.width = Math.min(width, 4096);
  canvas.height = height;
  ctx.font = font;
  ctx.textAlign = 'center';
  ctx.textBaseline = 'alphabetic';
  lines.forEach((l, i) => ctx.fillText(l, canvas.width / 2, size * 0.86 + i * lead, canvas.width - 10));
  const alpha = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
  const inside = (x: number, y: number) => alpha[(Math.floor(y) * canvas.width + Math.floor(x)) * 4 + 3] > 110;

  // Each man holds his shield flat overhead, so the letters read as solid colour from above.
  // A shield is about 0.66 m wide and 1.08 m long, which sets the spacing.
  const deep = 1.42;
  const collect = (step: number) => {
    const points: number[] = [];
    let row = 0;
    for (let y = step / 2; y < canvas.height; y += step * deep, row++) {
      for (let x = (row % 2 ? 0.75 : 0.25) * step; x < canvas.width; x += step) {
        if (inside(x, y)) points.push(x, y);
      }
    }
    return points;
  };

  let lo = 1.2, hi = 60, points = collect(lo);
  if (points.length === 0) return { slots: new Float32Array(0), count: 0 };
  for (let i = 0; i < 22; i++) {
    const mid = (lo + hi) / 2;
    const p = collect(mid);
    if (p.length / 2 >= LEGION) { lo = mid; points = p; } else hi = mid;
  }
  const step = lo;
  const total = points.length / 2;
  const count = Math.min(LEGION, total);
  const metres = 0.72 / step;
  const slots = new Float32Array(count * SLOT);
  for (let i = 0; i < count; i++) {
    const k = Math.floor((i * total) / count) * 2;
    const x = (points[k] - canvas.width / 2) * metres;
    const z = (points[k + 1] - canvas.height / 2) * metres;
    slots.set([x + jitter(i) * 0.02, z + jitter(i, 1) * 0.02, jitter(i, 2) * 0.03, 1, 1, Tint.red, 0], i * SLOT);
  }
  return { slots, count, posts: { standards: [], centurions: [] } };
}

/** Break into the number of lines whose shape best matches the space available. */
function wrap(text: string, aspect: number): string[] {
  const words = text.split(' ');
  let best = [text], score = Infinity;
  for (let n = 1; n <= Math.min(words.length, 4); n++) {
    const lines = balance(words, n);
    const longest = Math.max(...lines.map((l) => l.length));
    const shape = (longest * 0.36) / (lines.length * 0.86);
    const s = Math.abs(Math.log(shape / aspect));
    if (s < score) { score = s; best = lines; }
  }
  return best;
}

function balance(words: string[], n: number): string[] {
  const target = words.join(' ').length / n;
  const lines: string[] = [];
  let line = '';
  for (const w of words) {
    const next = line ? `${line} ${w}` : w;
    if (line && lines.length < n - 1 && Math.abs(next.length - target) > Math.abs(line.length - target)) {
      lines.push(line);
      line = w;
    } else line = next;
  }
  if (line) lines.push(line);
  return lines;
}
