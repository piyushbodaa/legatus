/**
 * Low-polygon models, built in code. Each vertex is nine floats:
 * position (3), normal (3), part id, u, v. The vertex shader poses each part separately.
 */

export const VERTEX = 9;

/** Must match the ids used in shaders.ts. */
export const Part = {
  shieldFront: 0,
  shieldBack: 1,
  rim: 2,
  helmet: 3,
  torso: 4,
  leg: 5,
  spear: 6,
  pole: 7,
  flag: 8,
  crest: 9,
} as const;

export interface Mesh {
  vertices: Float32Array;
  indices: Uint16Array;
}

type V3 = [number, number, number];

class Builder {
  data: number[] = [];
  tri(part: number, a: V3, b: V3, c: V3, na: V3, nb: V3, nc: V3, ua = [0, 0], ub = [0, 0], uc = [0, 0]) {
    this.data.push(...a, ...na, part, ua[0], ua[1], ...b, ...nb, part, ub[0], ub[1], ...c, ...nc, part, uc[0], uc[1]);
  }
  quad(part: number, p: V3[], n: V3[], uv = [[0, 0], [0, 0], [0, 0], [0, 0]]) {
    this.tri(part, p[0], p[1], p[2], n[0], n[1], n[2], uv[0], uv[1], uv[2]);
    this.tri(part, p[0], p[2], p[3], n[0], n[2], n[3], uv[0], uv[2], uv[3]);
  }
  /** Share identical vertices, so the GPU poses each one once instead of once per triangle. */
  mesh(): Mesh {
    const seen = new Map<string, number>();
    const vertices: number[] = [], indices: number[] = [];
    for (let i = 0; i < this.data.length; i += VERTEX) {
      const vertex = this.data.slice(i, i + VERTEX);
      const key = vertex.map((v) => Math.round(v * 1e4)).join();
      if (!seen.has(key)) {
        seen.set(key, seen.size);
        vertices.push(...vertex);
      }
      indices.push(seen.get(key)!);
    }
    return { vertices: new Float32Array(vertices), indices: new Uint16Array(indices) };
  }
}

/** Shield: a section of a cylinder. uv is in metres from the centre, for painting the emblem. */
function shield(b: Builder, segments: number, thick: boolean) {
  const spread = 0.76, R = 0.46, H = 0.54, T = 0.035;
  const at = (i: number, r: number, y: number): V3 => {
    const a = -spread + (2 * spread * i) / segments;
    return [Math.sin(a) * r, y, Math.cos(a) * r - R];
  };
  const out = (i: number, s = 1): V3 => {
    const a = -spread + (2 * spread * i) / segments;
    return [Math.sin(a) * s, 0, Math.cos(a) * s];
  };
  const u = (i: number) => (-spread + (2 * spread * i) / segments) * R;
  for (let i = 0; i < segments; i++) {
    b.quad(Part.shieldFront,
      [at(i, R, -H), at(i + 1, R, -H), at(i + 1, R, H), at(i, R, H)],
      [out(i), out(i + 1), out(i + 1), out(i)],
      [[u(i), -H], [u(i + 1), -H], [u(i + 1), H], [u(i), H]]);
    b.quad(Part.shieldBack,
      [at(i + 1, R - T, -H), at(i, R - T, -H), at(i, R - T, H), at(i + 1, R - T, H)],
      [out(i + 1, -1), out(i, -1), out(i, -1), out(i + 1, -1)]);
    if (thick) {
      const up: V3 = [0, 1, 0], down: V3 = [0, -1, 0];
      b.quad(Part.rim, [at(i, R, H), at(i + 1, R, H), at(i + 1, R - T, H), at(i, R - T, H)], [up, up, up, up]);
      b.quad(Part.rim, [at(i, R - T, -H), at(i + 1, R - T, -H), at(i + 1, R, -H), at(i, R, -H)], [down, down, down, down]);
    }
  }
  if (thick) {
    for (const [i, s] of [[0, -1], [segments, 1]] as const) {
      const n: V3 = [s * Math.cos(spread), 0, -Math.sin(spread)];
      const p = [at(i, R, -H), at(i, R - T, -H), at(i, R - T, H), at(i, R, H)];
      b.quad(Part.rim, s > 0 ? p : p.reverse(), [n, n, n, n]);
    }
  }
}

/**
 * Head and helmet in one: uv carries the angle around and the angle up, so the shader can paint
 * the face, the brow band and the bowl. A flange at the back guards the neck.
 */
function helmet(b: Builder, around: number, up: number) {
  const R = 0.15, low = -0.75;
  const angle = (i: number) => -Math.PI + (i / around) * 2 * Math.PI;
  const rise = (j: number) => low + (j / up) * (Math.PI / 2 - low);
  const at = (i: number, j: number): V3 => {
    const a = angle(i), e = rise(j);
    return [Math.sin(a) * Math.cos(e), Math.sin(e), Math.cos(a) * Math.cos(e)];
  };
  const p = (n: V3): V3 => [n[0] * R, n[1] * R * 1.16, n[2] * R * 1.08];
  for (let j = 0; j < up; j++) {
    for (let i = 0; i < around; i++) {
      const q = [at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)];
      const uv = [[angle(i), rise(j)], [angle(i + 1), rise(j)], [angle(i + 1), rise(j + 1)], [angle(i), rise(j + 1)]];
      b.tri(Part.helmet, p(q[0]), p(q[1]), p(q[2]), q[0], q[1], q[2], uv[0], uv[1], uv[2]);
      if (j < up - 1) b.tri(Part.helmet, p(q[0]), p(q[2]), p(q[3]), q[0], q[2], q[3], uv[0], uv[2], uv[3]);
    }
  }
  const steps = around > 6 ? 5 : 3, metal = [3, 1];
  for (let i = 0; i < steps; i++) {
    const a0 = Math.PI * 0.62 + (Math.PI * 0.76 * i) / steps, a1 = Math.PI * 0.62 + (Math.PI * 0.76 * (i + 1)) / steps;
    const v = (a: number, r: number, y: number): V3 => [Math.sin(a) * r, y, Math.cos(a) * r];
    const n: V3 = [0, 0.86, -0.5];
    b.quad(Part.helmet, [v(a0, 0.14, -0.05), v(a0, 0.235, -0.105), v(a1, 0.235, -0.105), v(a1, 0.14, -0.05)].reverse(), [n, n, n, n], [metal, metal, metal, metal]);
  }
}

/** A body turned on a lathe, y from 0 (waist) to 1 (neck). uv.y lets the shader draw armour bands. */
function torso(b: Builder, around: number, profile: [number, number][]) {
  const flat = 0.7;
  for (let j = 0; j < profile.length - 1; j++) {
    const [y0, r0] = profile[j], [y1, r1] = profile[j + 1];
    const slope = (r0 - r1) / Math.max(0.01, (y1 - y0) * 0.72);
    for (let i = 0; i < around; i++) {
      const a0 = (i / around) * 2 * Math.PI, a1 = ((i + 1) / around) * 2 * Math.PI;
      const n = (a: number): V3 => {
        const l = Math.hypot(1, slope);
        return [Math.sin(a) / l, slope / l, Math.cos(a) / l];
      };
      const v = (a: number, r: number, y: number): V3 => [Math.sin(a) * r, y, Math.cos(a) * r * flat];
      b.quad(Part.torso, [v(a0, r0, y0), v(a1, r0, y0), v(a1, r1, y1), v(a0, r1, y1)], [n(a0), n(a1), n(a1), n(a0)], [[0, y0], [0, y0], [0, y1], [0, y1]]);
    }
  }
}

/** A tapering prism from y 0 to 1. The shader stretches it to fit the pose. */
function prism(b: Builder, part: number, sides: number, r0: number, r1: number, x: number, z: number) {
  for (let i = 0; i < sides; i++) {
    const a0 = (i / sides) * 2 * Math.PI, a1 = ((i + 1) / sides) * 2 * Math.PI;
    const n0: V3 = [Math.sin(a0), 0, Math.cos(a0)], n1: V3 = [Math.sin(a1), 0, Math.cos(a1)];
    const v = (n: V3, r: number, y: number): V3 => [x + n[0] * r, y, z + n[2] * r];
    b.quad(part, [v(n0, r0, 0), v(n1, r0, 0), v(n1, r1, 1), v(n0, r1, 1)], [n0, n1, n1, n0], [[x, 0], [x, 0], [x, 1], [x, 1]]);
  }
}

export type Detail = 'high' | 'medium' | 'low';

const DETAIL = {
  high: { shield: 7, around: 10, up: 5, body: 8, profile: [[0, 0.2], [0.55, 0.235], [0.8, 0.255], [0.95, 0.19], [1.04, 0.07]] },
  medium: { shield: 4, around: 8, up: 4, body: 6, profile: [[0, 0.2], [0.8, 0.255], [0.95, 0.19], [1.04, 0.07]] },
  low: { shield: 3, around: 6, up: 3, body: 5, profile: [[0, 0.2], [0.8, 0.255], [1.02, 0.09]] },
} satisfies Record<Detail, { profile: [number, number][]; [size: string]: unknown }>;

export function soldier(detail: Detail): Mesh {
  const b = new Builder();
  const d = DETAIL[detail];
  shield(b, d.shield, detail === 'high');
  helmet(b, d.around, d.up);
  torso(b, d.body, d.profile as [number, number][]);
  prism(b, Part.leg, 3, 0.06, 0.09, -0.11, 0);
  prism(b, Part.leg, 3, 0.06, 0.09, 0.11, 0);
  prism(b, Part.spear, 3, 1, 1, 0, 0);
  return b.mesh();
}

/** The vexillum: a flag hung from a crossbar. It is also the project's logo. */
export function standard(): Mesh {
  const b = new Builder();
  prism(b, Part.pole, 5, 0.022, 0.022, 0, 0);
  const n: V3 = [0, 0, 1];
  const bar = (y: number, h: number, w: number, z: number) =>
    b.quad(Part.pole, [[-w, y, z], [w, y, z], [w, y + h, z], [-w, y + h, z]], [n, n, n, n], [[1, 0], [1, 0], [1, 1], [1, 1]]);
  bar(2.86, 0.05, 0.46, 0.03);
  // Finial
  b.tri(Part.pole, [-0.07, 3.02, 0.02], [0.07, 3.02, 0.02], [0, 3.3, 0.02], n, n, n, [1, 1], [1, 1], [1, 1]);
  const cols = 6, rows = 3, W = 0.4, top = 2.86, drop = 0.74;
  for (let i = 0; i < cols; i++) {
    for (let j = 0; j < rows; j++) {
      const v = (ci: number, rj: number): V3 => [-W + (2 * W * ci) / cols, top - (drop * rj) / rows, 0.045];
      const uv = (ci: number, rj: number) => [ci / cols, rj / rows];
      b.quad(Part.flag, [v(i, j + 1), v(i + 1, j + 1), v(i + 1, j), v(i, j)], [n, n, n, n],
        [uv(i, j + 1), uv(i + 1, j + 1), uv(i + 1, j), uv(i, j)]);
    }
  }
  return b.mesh();
}

/** A centurion's crest, worn sideways across the helmet so his men could find him. */
export function crest(): Mesh {
  const b = new Builder();
  const steps = 9, r0 = 0.15, r1 = 0.31, half = 0.022;
  for (const s of [1, -1]) {
    const n: V3 = [0, 0, s];
    for (let i = 0; i < steps; i++) {
      const a0 = -1.35 + (2.7 * i) / steps, a1 = -1.35 + (2.7 * (i + 1)) / steps;
      const v = (a: number, r: number): V3 => [Math.sin(a) * r, Math.cos(a) * r, half * s];
      const p = [v(a0, r0), v(a1, r0), v(a1, r1), v(a0, r1)];
      b.quad(Part.crest, s > 0 ? p : p.reverse(), [n, n, n, n], s > 0 ? [[0, 0], [0, 0], [0, 1], [0, 1]] : [[0, 1], [0, 1], [0, 0], [0, 0]]);
    }
  }
  return b.mesh();
}
