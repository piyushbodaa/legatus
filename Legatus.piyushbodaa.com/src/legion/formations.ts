/**
 * Where every soldier stands.
 *
 * Units are metres. +x is the viewer's right, +z is towards the viewer, and a soldier with
 * `face` 0 looks towards the viewer.
 *
 * The numbers are those of a full imperial legion on paper: ten cohorts, of which nine have six
 * centuries of 80 men and the first has five double centuries of 160. That is 59 centuries,
 * 640 tents of eight, and 5,120 men.
 */

export const LEGION = 5120;

/** Floats per slot: x, z, face, pose, roof, tint, mist. */
export const SLOT = 7;

/** Shield colours, by index. Must match `TINTS` in shaders.ts. */
export const Tint = { red: 0, bone: 1, ink: 2, ochre: 3 } as const;

/** Poses: 0 lies flat, KNEEL kneels, 1 stands. */
export const KNEEL = 0.6;

export interface Formation {
  /** SLOT floats for each soldier in the formation. */
  slots: Float32Array;
  count: number;
  /** Formations in the same family are the same units rearranged, so soldiers keep their places. */
  family?: string;
  /** Slots that carry a standard, and slots led by a centurion. Chosen evenly when left out. */
  posts?: { standards: number[]; centurions: number[] };
}

interface Place {
  x: number;
  z: number;
  face?: number;
  pose?: number;
  roof?: number;
  tint?: number;
  /** How far he has faded into the mist, 0 to 1. */
  mist?: number;
}

function build(places: Place[], family?: string): Formation {
  const slots = new Float32Array(places.length * SLOT);
  places.forEach((p, i) => {
    slots.set([p.x, p.z, p.face ?? 0, p.pose ?? 1, p.roof ?? 0, p.tint ?? Tint.red, p.mist ?? 0], i * SLOT);
  });
  return { slots, count: places.length, family };
}

/** Small repeatable noise, so ranks look like people and not like a grid. */
export function jitter(i: number, salt = 0): number {
  const s = Math.sin(i * 127.1 + salt * 311.7) * 43758.5453;
  return (s - Math.floor(s)) * 2 - 1;
}

/* ---------------------------------------------------------------- the legion in its real units */

export interface Unit {
  /** Centre of the unit on the ground. */
  x: number;
  z: number;
  /** Half width and half depth. */
  hw: number;
  hd: number;
  first: number;
  count: number;
}

export interface OrderOfBattle extends Formation {
  cohorts: Unit[];
  centuries: Unit[];
  tents: Unit[];
}

interface Spacing {
  file: number;
  rank: number;
  tentX: number;
  tentZ: number;
  centuryX: number;
  centuryZ: number;
  cohortX: number;
  cohortZ: number;
  /** How far the centurion stands out from the front corner of his century, across and forwards. */
  lead: [number, number];
}

/** Close order, as the legion stands in the opening scene. */
export const CLOSE: Spacing = {
  file: 1.02, rank: 1.5, tentX: 0, tentZ: 0, centuryX: 0.9, centuryZ: 1.6, cohortX: 4.6, cohortZ: 7, lead: [0, 0],
};

/** Open order, so that every tent of eight can be seen. */
export const OPEN: Spacing = {
  file: 1.1, rank: 1.5, tentX: 1.1, tentZ: 1.3, centuryX: 4.2, centuryZ: 5.2, cohortX: 14, cohortZ: 17, lead: [-1.5, 1],
};

/**
 * Ten cohorts in three lines of four, three and three. The first cohort holds the legion's right,
 * which is the viewer's left.
 */
export function orderOfBattle(s: Spacing): OrderOfBattle {
  const places: Place[] = new Array(LEGION);
  const cohorts: Unit[] = [];
  const centuries: Unit[] = [];
  const tents: Unit[] = [];

  // A tent is 4 files by 2 ranks. A century is 2 tents wide and 5 deep (10 deep when doubled).
  const tentW = 4 * s.file + s.tentX;
  const tentD = 2 * s.rank + s.tentZ;
  const centuryW = 2 * tentW + s.centuryX;
  const centuryD = (rows: number) => rows * tentD + s.centuryZ;

  const layout = [[0, 1, 2, 3], [4, 5, 6], [7, 8, 9]];
  const across = (c: number) => (c === 0 ? 5 : 3);
  const cohortW = (c: number) => across(c) * centuryW;
  const cohortD = 2 * centuryD(5);
  const frontW = layout[0].reduce((w, c) => w + cohortW(c), 0) + 3 * s.cohortX;

  let index = 0;
  const boxes = new Map<number, { x0: number; z0: number }>();
  layout.forEach((row, r) => {
    const own = row.reduce((w, c) => w + cohortW(c), 0);
    const gap = (frontW - own) / (row.length - (r === 0 ? 1 : 0) + (r === 0 ? 0 : 1));
    let x = -frontW / 2 + (r === 0 ? 0 : gap);
    for (const c of row) {
      boxes.set(c, { x0: x, z0: -r * (cohortD + s.cohortZ) });
      x += cohortW(c) + gap;
    }
  });

  for (let c = 0; c < 10; c++) {
    const { x0, z0 } = boxes.get(c)!;
    const cohortFirst = index;
    const doubled = c === 0;
    for (let k = 0; k < (doubled ? 5 : 6); k++) {
      const col = doubled ? k : k % 3;
      const row = doubled ? 0 : Math.floor(k / 3);
      const rows = doubled ? 10 : 5;
      const cx = x0 + col * centuryW;
      const cz = z0 - row * centuryD(5);
      const centuryFirst = index;
      for (let t = 0; t < rows * 2; t++) {
        const tx = cx + (t % 2) * tentW;
        const tz = cz - Math.floor(t / 2) * tentD - (doubled && t >= 10 ? s.centuryZ : 0);
        const tentFirst = index;
        for (let m = 0; m < 8; m++) {
          const file = m % 4;
          const rank = Math.floor(m / 4);
          places[index] = {
            x: tx + (file + 0.5) * s.file + jitter(index) * 0.05,
            z: tz - rank * s.rank + jitter(index, 1) * 0.07,
            face: jitter(index, 2) * 0.05,
          };
          index++;
        }
        tents.push(unit(places, tentFirst, 8));
      }
      places[centuryFirst].x += s.lead[0];
      places[centuryFirst].z += s.lead[1];
      centuries.push(unit(places, centuryFirst, rows * 16));
    }
    cohorts.push(unit(places, cohortFirst, index - cohortFirst));
  }

  // Centre the whole legion on the origin.
  const all = unit(places, 0, LEGION);
  for (const p of places) {
    p.x -= all.x;
    p.z -= all.z;
  }
  for (const u of [...cohorts, ...centuries, ...tents]) {
    u.x -= all.x;
    u.z -= all.z;
  }
  const posts = { standards: centuries.map((c) => c.first + 3), centurions: centuries.map((c) => c.first) };
  return { ...build(places, 'legion'), posts, cohorts, centuries, tents };
}

function unit(places: Place[], first: number, count: number): Unit {
  let x0 = Infinity, x1 = -Infinity, z0 = Infinity, z1 = -Infinity;
  for (let i = first; i < first + count; i++) {
    const p = places[i];
    x0 = Math.min(x0, p.x); x1 = Math.max(x1, p.x);
    z0 = Math.min(z0, p.z); z1 = Math.max(z1, p.z);
  }
  return { x: (x0 + x1) / 2, z: (z0 + z1) / 2, hw: (x1 - x0) / 2, hd: (z1 - z0) / 2, first, count };
}

/* -------------------------------------------------------------------- formations you can order */

/** Testudo: shields locked in front, along the sides and overhead. 80 files by 64 ranks. */
export function testudo(): Formation {
  const files = 80, ranks = 64, fx = 0.68, fz = 0.8;
  const places: Place[] = [];
  for (let r = 0; r < ranks; r++) {
    for (let f = 0; f < files; f++) {
      const front = r === 0, back = r === ranks - 1, left = f === 0, right = f === files - 1;
      const edge = front || back || left || right;
      places.push({
        x: (f - (files - 1) / 2) * fx,
        z: -(r - (ranks - 1) / 2) * fz,
        face: front ? 0 : back ? Math.PI : left ? -Math.PI / 2 : right ? Math.PI / 2 : 0,
        roof: edge ? 0 : 1,
      });
    }
  }
  return build(places);
}

/** Cuneus: the wedge. Each rank is two men wider than the one in front of it. */
export function wedge(): Formation {
  const places: Place[] = [];
  const fx = 0.98, fz = 1.35;
  const rows = Math.ceil(Math.sqrt(LEGION));
  for (let r = 0; r < rows; r++) {
    const wide = 2 * r + 1;
    for (let f = 0; f < wide && places.length < LEGION; f++) {
      const x = (f - r) * fx;
      places.push({ x: x + jitter(places.length) * 0.05, z: (rows / 2 - r) * fz, face: (x / (rows * fx)) * 0.5 });
    }
  }
  return build(places);
}

/** Orbis: rings facing outwards, for when you are surrounded. */
export function orbis(): Formation {
  const places: Place[] = [];
  let radius = 45.5;
  while (places.length < LEGION && radius > 1) {
    const n = Math.min(LEGION - places.length, Math.floor((2 * Math.PI * radius) / 1.0));
    for (let i = 0; i < n; i++) {
      const a = (i / n) * 2 * Math.PI + radius;
      places.push({ x: Math.sin(a) * radius, z: Math.cos(a) * radius, face: a });
    }
    radius -= 1.35;
  }
  return build(places);
}

/** Triplex acies: three lines, each covering the gaps in the one ahead. The third line kneels. */
export function threeLines(): Formation {
  const places: Place[] = [];
  const files = 32, fx = 1.02, fz = 1.5, gap = 20;
  const period = files * fx + gap;
  const lines = [
    { ranks: 16, z: 38, shift: 0, pose: 1, tint: Tint.bone },
    { ranks: 16, z: 2, shift: 0.5, pose: 1, tint: Tint.red },
    { ranks: 8, z: -34, shift: 0, pose: KNEEL, tint: Tint.ink },
  ];
  for (const l of lines) {
    for (let b = 0; b < 4; b++) {
      const cx = (b - 1.5 + l.shift - 0.25) * period;
      for (let i = 0; i < files * l.ranks; i++) {
        places.push({
          x: cx + ((i % files) - (files - 1) / 2) * fx,
          z: l.z - Math.floor(i / files) * fz,
          pose: l.pose,
          tint: l.tint,
        });
      }
    }
  }
  return build(places);
}

/** At ease: the ranks dissolve and each tent of eight gathers in a circle. `shape` is the camp's width over its depth. */
export function atEase(shape = 1.4): Formation {
  const places: Place[] = [];
  const tents = LEGION / 8;
  const wide = 74 * Math.sqrt(shape), deep = 74 / Math.sqrt(shape);
  for (let t = 0; t < tents; t++) {
    // A sunflower spiral spreads the tents evenly. The noise makes it look less planned.
    const a = t * 2.39996;
    const r = Math.sqrt((t + 0.5) / tents) * (1 + jitter(t, 11) * 0.09);
    const x = Math.sin(a) * r * wide + jitter(t, 12) * 1.3, z = Math.cos(a) * r * deep + jitter(t, 13) * 1.3;
    const turn = jitter(t, 14) * Math.PI;
    for (let m = 0; m < 8; m++) {
      const n = places.length;
      const b = turn + (m / 8) * 2 * Math.PI + jitter(n, 5) * 0.16;
      const reach = 1.42 + jitter(n, 6) * 0.22;
      places.push({
        x: x + Math.sin(b) * reach,
        z: z + Math.cos(b) * reach,
        face: b + Math.PI + jitter(n, 7) * 0.35,
        pose: jitter(n, 8) > -0.2 ? KNEEL : 1,
      });
    }
  }
  return build(places);
}

/* ------------------------------------------------------------------------- scenes for the story */

/**
 * The three lines at a scale where you can see faces. `called` is how many lines have been sent
 * in: 1 the front line, 2 the second has stepped up through the gaps, 3 the veterans have risen.
 */
export function escalation(called: 1 | 2 | 3): Formation {
  const places: Place[] = [];
  const files = 14, fx = 1.05, fz = 1.55, blocks = 4;
  const period = files * fx * 2;
  const rows = [
    { ranks: 6, z: 15, shift: 0, tint: Tint.bone },
    { ranks: 6, z: -1, shift: 0.5, tint: Tint.red },
    { ranks: 4, z: -17, shift: 0, tint: Tint.ink },
  ];
  rows.forEach((l, line) => {
    // The line in action stands furthest forward. Lines already spent kneel behind it.
    const active = line === called - 1;
    const spent = line < called - 1;
    let z = l.z;
    if (called === 2) z = [2, 15, -17][line];
    if (called === 3) z = [-3, -1, 15][line];
    for (let b = 0; b < blocks; b++) {
      const cx = (b - (blocks - 1) / 2 + l.shift - 0.25) * period;
      for (let i = 0; i < files * l.ranks; i++) {
        const n = places.length;
        places.push({
          x: cx + ((i % files) - (files - 1) / 2) * fx + jitter(n) * (spent ? 0.22 : 0.05),
          z: z - Math.floor(i / files) * fz + jitter(n, 1) * (spent ? 0.3 : 0.06),
          face: jitter(n, 2) * (spent ? 0.5 : 0.05),
          pose: active ? 1 : KNEEL,
          tint: l.tint,
        });
      }
    }
  });
  return build(places, 'escalation');
}

/** The groups written on Vindolanda tablet 154, in the order they are placed on the field. */
export const REPORT = [
  { id: 'fit', count: 265 },
  { id: 'unfit', count: 31 },
  { id: 'away', count: 456 },
] as const;

/** 752 men: those fit for service in front, the sick on the ground, and the absent as shadows. */
export function strengthReport(): Formation & { groups: Record<string, Unit> } {
  const places: Place[] = [];
  const groups: Record<string, Unit> = {};
  const block = (id: string, count: number, files: number, x: number, z: number, more: Partial<Place>, fx = 1.12, fz = 1.6) => {
    const first = places.length;
    for (let i = 0; i < count; i++) {
      const n = places.length;
      places.push({
        x: x + ((i % files) - (files - 1) / 2) * fx + jitter(n) * 0.06,
        z: z - Math.floor(i / files) * fz + jitter(n, 1) * 0.08,
        face: jitter(n, 2) * 0.06,
        ...more,
      });
    }
    groups[id] = unit(places, first, count);
  };
  block('fit', 265, 27, -5.6, 14, { tint: Tint.red });
  block('unfit', 31, 6, 17.2, 13.6, { tint: Tint.ochre, pose: 0 }, 1.5, 2.0);
  block('away', 456, 38, 0, -9.5, { tint: Tint.bone, mist: 0.36 });
  return { ...build(places, 'report'), groups };
}

/** The same formation with some soldiers changed. They stay the same family, so nobody else moves. */
export function vary<T extends Formation>(f: T, change: (slot: Float32Array, i: number) => void): T {
  const slots = f.slots.slice();
  for (let i = 0; i < f.count; i++) change(slots.subarray(i * SLOT, i * SLOT + SLOT), i);
  return { ...f, slots };
}

export function bounds(f: Formation): { x0: number; x1: number; z0: number; z1: number } {
  let x0 = Infinity, x1 = -Infinity, z0 = Infinity, z1 = -Infinity;
  for (let i = 0; i < f.count; i++) {
    const x = f.slots[i * SLOT], z = f.slots[i * SLOT + 1];
    x0 = Math.min(x0, x); x1 = Math.max(x1, x);
    z0 = Math.min(z0, z); z1 = Math.max(z1, z);
  }
  return { x0, x1, z0, z1 };
}
