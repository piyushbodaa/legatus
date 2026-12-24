import { LEGION, SLOT, jitter, type Formation } from './formations';
import { VERTEX, crest, soldier, standard, type Detail, type Mesh } from './meshes';
import { GROUND_FRAGMENT, GROUND_VERTEX, SOLDIER_FRAGMENT, SOLDIER_VERTEX } from './shaders';

/** Floats per soldier on the GPU: from(4), to(4), mix(4), meta(4), tint(4). */
const INST = 20;
const OFFICERS = 59;

export interface View {
  /** The point the camera looks at. */
  x: number; y: number; z: number;
  dist: number;
  /** Radians. Pitch 0 is level with the ground, PI/2 is straight down. */
  pitch: number; yaw: number; fov: number;
  /** Moves the picture without turning the camera, in half screens. */
  sx: number; sy: number;
  /** Where the mist begins and ends, in metres from the eye. */
  near: number; far: number;
  /** How thickly mist covers the column of words on the left, 0 to 1. */
  veil: number;
}

export interface Palette {
  field: string; ground: string; shade: string;
  red: string; bone: string; ink: string; ochre: string;
}

export interface MarchOptions {
  /** Seconds between the first soldier setting off and the last. */
  stagger?: number;
  /** Multiplies marching time. */
  pace?: number;
  /** Be there already. */
  instant?: boolean;
}

const clamp = (v: number, a = 0, b = 1) => Math.min(b, Math.max(a, v));
const ramp = (a: number, b: number, v: number) => { const t = clamp((v - a) / (b - a)); return t * t * (3 - 2 * t); };
const mix = (a: number, b: number, t: number) => a + (b - a) * t;

interface Man { x: number; z: number; face: number; pose: number; roof: number; mist: number }

/** How far through his move a man is, eased. `o` is where his numbers start. */
const progress = (d: Float32Array, o: number, now: number) => ramp(0, 1, (now - d[o + 12]) / d[o + 13]);

/** Everyone on the field. The first OFFICERS men are the centurions, and the next OFFICERS carry the standards. */
class Ranks {
  readonly data = new Float32Array(LEGION * INST);
  dirty = true;
  private slotOf = new Int32Array(LEGION).fill(-1);
  private family = '';
  private man: Man = { x: 0, z: 0, face: 0, pose: 0, roof: 0, mist: 1 };

  constructor() {
    for (let i = 0; i < LEGION; i++) {
      this.data.set([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, -10, 1, (jitter(i, 9) + 1) / 2, 0, 0, 0, 0, 0], i * INST);
    }
  }

  /** The same arithmetic as the vertex shader, so a new order can interrupt an old one mid-march. */
  private sample(i: number, now: number): Man {
    const d = this.data, o = i * INST, m = this.man;
    const t = clamp((now - d[o + 12]) / d[o + 13]);
    const e = progress(d, o, now);
    const dx = d[o + 4] - d[o], dz = d[o + 5] - d[o + 1];
    const walks = Math.hypot(dx, dz) >= 0.35;
    m.x = d[o] + dx * e;
    m.z = d[o + 1] + dz * e;
    m.mist = mix(d[o + 10], d[o + 11], e);
    if (walks && t > 0 && t < 1) {
      const settle = ramp(0.78, 1, t);
      m.face = t < 0.06 ? d[o + 2] : t > 0.88 ? d[o + 6] : Math.atan2(dx, dz);
      m.pose = Math.max(mix(d[o + 3], d[o + 7], settle), ramp(0, 0.14, t) * (1 - ramp(0.8, 1, t)));
      m.roof = mix(d[o + 8] * (1 - ramp(0, 0.16, t)), d[o + 9], settle);
    } else {
      m.face = mix(d[o + 2], d[o + 6], e);
      m.pose = mix(d[o + 3], d[o + 7], e);
      m.roof = mix(d[o + 8], d[o + 9], e);
    }
    return m;
  }

  /** Give every man a slot and set him walking. Returns the time the last one arrives. */
  march(f: Formation, posts: Posts, now: number, still: boolean, { stagger = 0.7, pace = 1 }: MarchOptions = {}): number {
    const { data, slotOf } = this;
    const cur = new Float32Array(LEGION * 6);
    for (let i = 0; i < LEGION; i++) {
      const m = this.sample(i, now);
      cur.set([m.x, m.z, m.face, m.pose, m.roof, m.mist], i * 6);
    }

    // The same units in a new arrangement keep their places in the ranks. Otherwise officers go to their
    // posts first, and everyone else fills in around them.
    if (!f.family || f.family !== this.family) {
      slotOf.fill(-1);
      const officers = new Set([...posts.centurions, ...posts.standards]);
      const men = range(0, LEGION), slots = range(0, f.count);
      this.assign(men.slice(0, OFFICERS), posts.centurions, f, cur);
      this.assign(men.slice(OFFICERS, OFFICERS * 2), posts.standards, f, cur);
      this.assign(men.filter((i) => slotOf[i] < 0), slots.filter((k) => !officers.has(k)), f, cur);
    }
    this.family = f.family ?? '';

    let front = -Infinity, back = Infinity;
    for (let k = 0; k < f.count; k++) {
      const z = f.slots[k * SLOT + 1];
      front = Math.max(front, z); back = Math.min(back, z);
    }
    const depth = Math.max(1, front - back);
    let end = now;
    for (let i = 0; i < LEGION; i++) {
      const o = i * INST, c = i * 6, slot = slotOf[i];
      const wasHidden = cur[c + 5] >= 0.5;
      let x = cur[c], z = cur[c + 1], face = cur[c + 2], pose = cur[c + 3], roof = cur[c + 4], gone = 1;
      if (slot >= 0) {
        const k = slot * SLOT;
        x = f.slots[k]; z = f.slots[k + 1]; face = f.slots[k + 2]; pose = f.slots[k + 3]; roof = f.slots[k + 4];
        gone = f.slots[k + 6];
        if (wasHidden) cur.set([x, z, face, pose, roof, 1], c);
      }
      // Take the short way round when turning.
      const from = cur[c + 2];
      const turn = Math.atan2(Math.sin(face - from), Math.cos(face - from));
      const far = Math.hypot(x - cur[c], z - cur[c + 1]);
      const order = slot >= 0 ? (front - z) / depth : 0.5;
      const delay = still ? now - 10 : now + order * stagger + Math.abs(jitter(i, 3)) * 0.16;
      const time = still ? 0.001 : clamp(0.85 + far / 40, 0.85, 2.5) * pace * (1 + jitter(i, 4) * 0.07);
      data[o] = cur[c]; data[o + 1] = cur[c + 1]; data[o + 2] = from; data[o + 3] = cur[c + 3];
      data[o + 4] = x; data[o + 5] = z; data[o + 6] = from + turn; data[o + 7] = pose;
      data[o + 8] = cur[c + 4]; data[o + 9] = roof; data[o + 10] = cur[c + 5]; data[o + 11] = gone;
      data[o + 12] = delay; data[o + 13] = time;
      data[o + 16] = data[o + 17];
      if (slot >= 0) data[o + 17] = f.slots[slot * SLOT + 5];
      if (wasHidden) data[o + 16] = data[o + 17];
      end = Math.max(end, delay + time);
    }
    this.dirty = true;
    return end;
  }

  /**
   * Pair men with places so that paths rarely cross: cut both crowds into the same number of columns,
   * then match them up from front to back. Men waiting in the mist fill whatever is left.
   */
  private assign(men: number[], places: number[], f: Formation, cur: Float32Array) {
    const mx = (i: number) => cur[i * 6], mz = (i: number) => cur[i * 6 + 1];
    const px = (k: number) => f.slots[k * SLOT], pz = (k: number) => f.slots[k * SLOT + 1];
    const seen = men.filter((i) => cur[i * 6 + 5] < 0.5), hidden = men.filter((i) => cur[i * 6 + 5] >= 0.5);
    const n = Math.min(seen.length, places.length);
    const strips = Math.max(1, Math.round(Math.sqrt(n * 1.6)));
    const chosen = thin(columns(places, px, pz, strips), n);
    const a = columns(thin(columns(seen, mx, mz, strips), n), mx, mz, strips);
    const b = columns(chosen, px, pz, strips);
    for (let k = 0; k < n; k++) this.slotOf[a[k]] = b[k];
    const used = new Set(chosen);
    const rest = places.filter((k) => !used.has(k));
    for (let k = 0; k < rest.length && k < hidden.length; k++) this.slotOf[hidden[k]] = rest[k];
  }

  /** Change shield colours in place. */
  paint(tint: (slot: number) => number) {
    for (let i = 0; i < LEGION; i++) {
      const o = i * INST;
      this.data[o + 16] = this.data[o + 17];
      if (this.slotOf[i] >= 0) this.data[o + 17] = tint(this.slotOf[i]);
    }
    this.dirty = true;
  }

  /** Whether a man is standing at one of these posts. */
  holds(i: number, posts: number[]) {
    return posts.includes(this.slotOf[i]);
  }
}

/** What the officers carry: the standards, and the centurions' crests. It goes wherever they go. */
class Kit {
  readonly data = new Float32Array(OFFICERS * INST);
  dirty = true;

  /** `first` is the index of the first man who carries one. */
  constructor(private first: number) {
    for (let k = 0; k < OFFICERS; k++) this.data.set([1, 1, -10, 1], k * INST + 10);
  }

  /** Copy the men's movements. An officer without a post puts his kit away until he has one again. */
  follow(men: Ranks, posts: number[], now: number) {
    for (let k = 0; k < OFFICERS; k++) {
      const o = k * INST, i = this.first + k;
      const mist = mix(this.data[o + 10], this.data[o + 11], progress(this.data, o, now));
      this.data.set(men.data.subarray(i * INST, i * INST + INST), o);
      this.data[o + 10] = mist;
      if (!men.holds(i, posts)) this.data[o + 11] = 1;
    }
    this.dirty = true;
  }
}

const range = (from: number, to: number) => Array.from({ length: Math.max(0, to - from) }, (_, i) => from + i);

/** Sort into columns by x, then front to back within each column. */
function columns(ids: number[], x: (i: number) => number, z: (i: number) => number, strips: number): number[] {
  const byX = [...ids].sort((a, b) => x(a) - x(b));
  const wide = Math.max(1, Math.ceil(byX.length / strips));
  const out: number[] = [];
  for (let i = 0; i < byX.length; i += wide) out.push(...byX.slice(i, i + wide).sort((a, b) => z(b) - z(a)));
  return out;
}

/** Pick n items spread evenly through a list. */
function thin(ids: number[], n: number): number[] {
  if (n >= ids.length) return ids;
  return Array.from({ length: n }, (_, i) => ids[Math.floor((i * ids.length) / n)]);
}

function linear(hex: string): [number, number, number] {
  const n = parseInt(hex.slice(1), 16);
  return [n >> 16, (n >> 8) & 255, n & 255].map((c) => {
    const v = c / 255;
    return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
  }) as [number, number, number];
}

interface Program { program: WebGLProgram; at: (name: string) => WebGLUniformLocation | null }
interface Model { vao: WebGLVertexArrayObject; count: number }

export class Legion {
  private gl: WebGL2RenderingContext;
  private figures: Program;
  private earth: Program;
  private men = new Ranks();
  private crests = new Kit(0);
  private standards = new Kit(OFFICERS);
  private buffers = new Map<Ranks | Kit, WebGLBuffer>();
  private models: Record<Detail | 'standard' | 'crest', Model>;
  private detail: Detail;
  private scale = 1;

  private view: View;
  private viewFrom: View;
  private viewTo: View;
  private viewStart = 0;
  private viewTime = 0.001;

  private paintStart = -10;
  private busyUntil = 0;
  private wind = 1;
  private windClock = 0;
  private restless = 0;
  private pointer = { x: 0, y: 0, on: 0, want: 0, px: 0, py: 0, wx: 0, wz: 0 };
  private clock = 0;
  private last = 0;
  private raf = 0;
  private paused = false;
  private slow = 0;
  private listeners = new Set<() => void>();
  readonly eye = { x: 0, y: 0, z: 0 };
  /** Right edge of the column of words, in CSS pixels. */
  column = 0;
  private camera = new Float32Array(16);

  constructor(
    private canvas: HTMLCanvasElement,
    private palette: Palette,
    view: View,
    private options: { still: boolean; detail: Detail },
  ) {
    const gl = canvas.getContext('webgl2', { antialias: true, alpha: false, powerPreference: 'high-performance' });
    if (!gl) throw new Error('WebGL 2 is not available');
    this.gl = gl;
    this.detail = options.detail;
    this.view = { ...view };
    this.viewFrom = { ...view };
    this.viewTo = { ...view };
    this.figures = this.compile(SOLDIER_VERTEX, SOLDIER_FRAGMENT);
    this.earth = this.compile(GROUND_VERTEX, GROUND_FRAGMENT);
    for (const h of [this.men, this.standards, this.crests]) this.buffers.set(h, gl.createBuffer()!);
    this.models = {
      high: this.model(soldier('high'), this.men),
      medium: this.model(soldier('medium'), this.men),
      low: this.model(soldier('low'), this.men),
      standard: this.model(standard(), this.standards),
      crest: this.model(crest(), this.crests),
    };
    this.resize();
  }

  /* ------------------------------------------------------------------------------ public orders */

  /** Send the whole legion to a new formation. */
  march(f: Formation, options?: MarchOptions) {
    const now = this.clock;
    const posts = f.posts ?? musterPosts(f);
    const still = this.options.still || !!options?.instant;
    const end = this.men.march(f, posts, now, still, options);
    this.standards.follow(this.men, posts.standards, now);
    this.crests.follow(this.men, posts.centurions, now);
    this.paintStart = now;
    this.busy(end + 0.1);
  }

  /** Change shield colours without moving anyone. */
  paint(tint: (slot: number) => number) {
    this.men.paint(tint);
    this.paintStart = this.clock;
    this.busy(this.clock + 0.6);
  }

  look(view: View, seconds = 1.6) {
    this.viewFrom = { ...this.view };
    this.viewTo = { ...view };
    this.viewStart = this.clock;
    this.viewTime = this.options.still ? 0.001 : seconds;
    this.busy(this.clock + this.viewTime + 0.05);
  }

  /** Tell the legion where the pointer is, in CSS pixels. Null when it leaves. */
  notice(at: { x: number; y: number } | null) {
    if (this.options.still) return;
    if (at) {
      const r = this.canvas.getBoundingClientRect();
      this.pointer.px = ((at.x - r.left) / r.width) * 2 - 1;
      this.pointer.py = 1 - ((at.y - r.top) / r.height) * 2;
      if (this.pointer.want === 0 && this.pointer.on < 0.02) {
        this.pointer.x = this.pointer.px;
        this.pointer.y = this.pointer.py;
        this.aim(1);
      }
    }
    this.pointer.want = at ? 1 : 0;
    this.stir(2.5);
  }

  /** Keep the flags moving for a while. */
  stir(seconds = 5) {
    this.restless = Math.max(this.restless, this.clock + seconds);
    this.wake();
  }

  pause(paused: boolean) {
    this.paused = paused;
    if (!paused) this.wake();
  }

  onFrame(fn: () => void) {
    this.listeners.add(fn);
  }

  resize() {
    const ratio = Math.min(window.devicePixelRatio || 1, 2) * this.scale;
    const w = Math.max(1, Math.round(this.canvas.clientWidth * ratio));
    const h = Math.max(1, Math.round(this.canvas.clientHeight * ratio));
    if (this.canvas.width !== w || this.canvas.height !== h) {
      this.canvas.width = w;
      this.canvas.height = h;
    }
    this.busy(this.clock + 0.05);
  }

  get aspect() {
    return this.canvas.clientWidth / Math.max(1, this.canvas.clientHeight);
  }

  /** Where a point on the field appears on screen, in CSS pixels. */
  project(x: number, y: number, z: number): { x: number; y: number; ahead: boolean } {
    const m = this.camera;
    const w = m[3] * x + m[7] * y + m[11] * z + m[15];
    const cx = (m[0] * x + m[4] * y + m[8] * z + m[12]) / w;
    const cy = (m[1] * x + m[5] * y + m[9] * z + m[13]) / w;
    return { x: ((cx + 1) / 2) * this.canvas.clientWidth, y: ((1 - cy) / 2) * this.canvas.clientHeight, ahead: w > 0 };
  }

  /* ----------------------------------------------------------------------------------- the loop */

  private busy(until: number) {
    this.busyUntil = Math.max(this.busyUntil, until);
    this.wake();
  }

  private wake() {
    if (this.raf || this.paused) return;
    this.last = 0;
    this.raf = requestAnimationFrame(this.frame);
  }

  private frame = (ms: number) => {
    this.raf = 0;
    if (this.paused) return;
    const gap = this.last ? (ms - this.last) / 1000 : 1 / 60;
    const dt = Math.min(gap, 1 / 20);
    this.last = ms;
    this.clock += dt;
    this.pace(gap);

    const calm = this.clock > this.restless && this.clock > this.busyUntil;
    this.wind += ((calm || this.options.still ? 0 : 1) - this.wind) * (1 - Math.exp(-dt * 1.4));
    this.windClock += dt * this.wind;
    this.pointer.on += (this.pointer.want - this.pointer.on) * (1 - Math.exp(-dt * 5));
    const settling = Math.abs(this.pointer.want - this.pointer.on) > 0.004;

    this.draw(dt);
    for (const fn of this.listeners) fn();
    if (this.clock < this.busyUntil || !calm || settling || this.wind > 0.01) this.raf = requestAnimationFrame(this.frame);
  };

  /** If this machine cannot keep up, draw fewer pixels and simpler soldiers. */
  private pace(gap: number) {
    if (gap > 0.2) return;
    this.slow = this.slow * 0.94 + (gap > 1 / 34 ? 1 : 0) * 0.06;
    if (this.slow > 0.75) {
      this.slow = 0;
      if (this.detail === 'high') this.detail = 'medium';
      else if (this.scale > 0.8) this.scale = 0.75;
      else if (this.detail === 'medium') this.detail = 'low';
      else if (this.scale > 0.5) this.scale = 0.5;
      this.resize();
    }
  }

  private stepView() {
    const t = clamp((this.clock - this.viewStart) / this.viewTime);
    const s = t < 1 ? 1 - (1 - ramp(-0.35, 1, t)) / (1 - ramp(-0.35, 1, 0)) : 1;
    const a = this.viewFrom, b = this.viewTo, v = this.view;
    v.dist = Math.exp(mix(Math.log(a.dist), Math.log(b.dist), s));
    // When zooming, move towards the target in step with the distance so it never leaves the frame.
    const zoom = Math.abs(a.dist - b.dist) / Math.max(a.dist, b.dist);
    const byZoom = Math.abs(a.dist - b.dist) > 1e-3 ? (a.dist - v.dist) / (a.dist - b.dist) : s;
    const p = mix(s, byZoom, ramp(0.15, 0.5, zoom));
    v.x = mix(a.x, b.x, p); v.y = mix(a.y, b.y, p); v.z = mix(a.z, b.z, p);
    for (const k of ['pitch', 'yaw', 'fov', 'sx', 'sy', 'veil'] as const) v[k] = mix(a[k], b[k], s);
    v.near = Math.exp(mix(Math.log(a.near), Math.log(b.near), s));
    v.far = Math.exp(mix(Math.log(a.far), Math.log(b.far), s));
  }

  /** Point the shields at the cursor by finding where it lands on the field. */
  private aim(k: number) {
    const p = this.pointer, v = this.view;
    p.x += (p.px - p.x) * k;
    p.y += (p.py - p.y) * k;
    const tan = Math.tan(v.fov / 2);
    const rx = (p.x - v.sx) * tan * this.aspect, ry = (p.y - v.sy) * tan;
    const cp = Math.cos(v.pitch), sp = Math.sin(v.pitch), cy = Math.cos(v.yaw), sy = Math.sin(v.yaw);
    const f = [-sy * cp, -sp, -cy * cp], r = [cy, 0, -sy], u = [-sy * sp, cp, -cy * sp];
    const d = [0, 1, 2].map((i) => f[i] + r[i] * rx + u[i] * ry);
    const t = d[1] < -0.02 ? (0.8 - this.eye.y) / d[1] : v.far;
    const reach = Math.min(t, v.far);
    p.wx = this.eye.x + d[0] * reach;
    p.wz = this.eye.z + d[2] * reach;
  }

  private draw(dt: number) {
    const { gl, view: v } = this;
    this.stepView();
    this.aim(1 - Math.exp(-dt * 9));
    const drift = this.pointer.on * 0.018;
    this.setCamera({ ...v, yaw: v.yaw - this.pointer.x * drift, pitch: v.pitch - this.pointer.y * drift * 0.5 });

    for (const [host, buffer] of this.buffers) {
      if (!host.dirty) continue;
      gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
      gl.bufferData(gl.ARRAY_BUFFER, host.data, gl.DYNAMIC_DRAW);
      host.dirty = false;
    }

    const c = this.palette;
    const n = parseInt(c.field.slice(1), 16);
    gl.viewport(0, 0, this.canvas.width, this.canvas.height);
    gl.clearColor((n >> 16) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255, 1);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    gl.disable(gl.DEPTH_TEST);

    const ratio = this.canvas.width / Math.max(1, this.canvas.clientWidth);
    const edge = Math.max(1, this.column) * ratio;

    const e = this.earth;
    gl.useProgram(e.program);
    gl.uniform3f(e.at('uVeil'), edge * 0.7, edge * 2, v.veil);       // the ground fades in slowly
    gl.uniformMatrix4fv(e.at('uCamera'), false, this.camera);
    gl.uniform3f(e.at('uEye'), this.eye.x, this.eye.y, this.eye.z);
    gl.uniform3fv(e.at('uField'), linear(c.field));
    gl.uniform3fv(e.at('uGround'), linear(c.ground));
    gl.uniform2f(e.at('uFog'), v.near, v.far);
    gl.bindVertexArray(null);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);

    const s = this.figures;
    gl.useProgram(s.program);
    gl.uniform3f(s.at('uVeil'), edge * 0.92, edge * 1.14, v.veil);
    gl.uniform1f(s.at('uWidth'), this.canvas.width);
    gl.uniformMatrix4fv(s.at('uCamera'), false, this.camera);
    gl.uniform3f(s.at('uEye'), this.eye.x, this.eye.y, this.eye.z);
    gl.uniform3fv(s.at('uSun'), SUN);
    gl.uniform1f(s.at('uTime'), this.clock);
    gl.uniform1f(s.at('uPaint'), this.options.still ? 1 : ramp(0, 0.5, this.clock - this.paintStart));
    gl.uniform1f(s.at('uWind'), this.wind);
    gl.uniform4f(s.at('uPointer'), this.pointer.wx, this.pointer.wz, clamp(v.dist * 0.34, 5, 34), this.pointer.on);
    gl.uniform3fv(s.at('uTints'), [...linear(c.red), ...linear(c.bone), ...linear(c.ink), ...linear(c.ochre)]);
    gl.uniform3fv(s.at('uField'), linear(c.field));
    gl.uniform3fv(s.at('uShade'), linear(c.shade));
    gl.uniform2f(s.at('uFog'), v.near, v.far);

    const { [this.detail]: men, low: shadows, standard: flags, crest: crests } = this.models;
    gl.uniform1f(s.at('uShadow'), 1);
    this.instances(shadows, LEGION);
    this.instances(flags, OFFICERS);
    this.instances(crests, OFFICERS);
    gl.enable(gl.DEPTH_TEST);
    gl.uniform1f(s.at('uShadow'), 0);
    this.instances(men, LEGION);
    this.instances(flags, OFFICERS);
    this.instances(crests, OFFICERS);
  }

  private instances(m: Model, count: number) {
    this.gl.bindVertexArray(m.vao);
    this.gl.drawElementsInstanced(this.gl.TRIANGLES, m.count, this.gl.UNSIGNED_SHORT, 0, count);
  }

  private setCamera(v: View) {
    const cp = Math.cos(v.pitch), sp = Math.sin(v.pitch), cy = Math.cos(v.yaw), sy = Math.sin(v.yaw);
    const ex = v.x + v.dist * sy * cp, ey = v.y + v.dist * sp, ez = v.z + v.dist * cy * cp;
    Object.assign(this.eye, { x: ex, y: ey, z: ez });
    const r = [cy, 0, -sy], u = [-sy * sp, cp, -cy * sp], b = [sy * cp, sp, cy * cp];
    const tx = -(r[0] * ex + r[2] * ez), ty = -(u[0] * ex + u[1] * ey + u[2] * ez), tz = -(b[0] * ex + b[1] * ey + b[2] * ez);
    const f = 1 / Math.tan(v.fov / 2), a = this.aspect;
    const zn = Math.max(0.25, v.dist * 0.02), zf = v.far * 1.6;
    const A = (zf + zn) / (zn - zf), B = (2 * zf * zn) / (zn - zf);
    const m = this.camera;
    for (let i = 0; i < 3; i++) {
      m[i * 4] = (f / a) * r[i] - v.sx * b[i];
      m[i * 4 + 1] = f * u[i] - v.sy * b[i];
      m[i * 4 + 2] = A * b[i];
      m[i * 4 + 3] = -b[i];
    }
    m[12] = (f / a) * tx - v.sx * tz;
    m[13] = f * ty - v.sy * tz;
    m[14] = A * tz + B;
    m[15] = -tz;
  }

  /* ---------------------------------------------------------------------------------- plumbing */

  private model({ vertices, indices }: Mesh, host: Ranks | Kit): Model {
    const gl = this.gl;
    const vao = gl.createVertexArray()!;
    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, vertices, gl.STATIC_DRAW);
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, indices, gl.STATIC_DRAW);
    for (let i = 0; i < 3; i++) {
      gl.enableVertexAttribArray(i);
      gl.vertexAttribPointer(i, 3, gl.FLOAT, false, VERTEX * 4, i * 12);
    }
    gl.bindBuffer(gl.ARRAY_BUFFER, this.buffers.get(host)!);
    for (let i = 0; i < 5; i++) {
      gl.enableVertexAttribArray(3 + i);
      gl.vertexAttribPointer(3 + i, 4, gl.FLOAT, false, INST * 4, i * 16);
      gl.vertexAttribDivisor(3 + i, 1);
    }
    gl.bindVertexArray(null);
    return { vao, count: indices.length };
  }

  private compile(vertex: string, fragment: string): Program {
    const gl = this.gl;
    const program = gl.createProgram()!;
    for (const [type, source] of [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, fragment]] as const) {
      const shader = gl.createShader(type)!;
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
      if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS) && !gl.isContextLost()) {
        throw new Error(gl.getShaderInfoLog(shader) ?? 'Shader did not compile');
      }
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS) && !gl.isContextLost()) {
      throw new Error(gl.getProgramInfoLog(program) ?? 'Program did not link');
    }
    const cache = new Map<string, WebGLUniformLocation | null>();
    return {
      program,
      at: (name) => {
        if (!cache.has(name)) cache.set(name, gl.getUniformLocation(program, name));
        return cache.get(name)!;
      },
    };
  }
}

/** Low winter sun, from the viewer's left. */
const SUN = (() => {
  const azimuth = -1.12, height = 0.5;
  const c = Math.cos(height);
  return [Math.sin(azimuth) * c, Math.sin(height), Math.cos(azimuth) * c];
})();

type Posts = NonNullable<Formation['posts']>;

/** Choose posts for the officers, spread evenly through the men who are on their feet with shields down. */
function musterPosts(f: Formation): Posts {
  const open: number[] = [];
  for (let i = 0; i < f.count; i++) if (f.slots[i * SLOT + 4] < 0.5 && f.slots[i * SLOT + 3] > 0.3) open.push(i);
  const n = Math.min(OFFICERS, Math.round(f.count / 87), Math.floor(open.length / 2));
  const at = (offset: number) => Array.from({ length: n }, (_, i) => open[Math.floor(((i + offset) * open.length) / n)]);
  return { standards: at(0.5), centurions: at(0.1) };
}
