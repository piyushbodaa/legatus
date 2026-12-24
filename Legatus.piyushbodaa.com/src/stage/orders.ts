import { atEase, orbis, testudo, threeLines, wedge, type Formation } from '../legion/formations';
import type { Angle } from '../legion/camera';

interface Order {
  words: string[];
  /** `shape` is the width over the height of the space they have to fill. */
  form: (shape: number) => Formation;
  angle: Angle;
  answer: string;
}

/** Orders the legion knows by name. Anything else is spelled out. */
const KNOWN: Order[] = [
  {
    words: ['testudo', 'tortoise', 'turtle', 'defend', 'shields', 'shields up', 'shield wall'],
    form: testudo,
    angle: { pitch: 0.5, yaw: 0.42 },
    answer: 'Testudo. Shields locked on every side.',
  },
  {
    words: ['wedge', 'cuneus', 'attack', 'charge', 'advance', 'spearhead'],
    form: wedge,
    angle: { pitch: 0.46 },
    answer: 'Cuneus, the wedge. The point hits first.',
  },
  {
    words: ['circle', 'orbis', 'ring', 'surround', 'surrounded'],
    form: orbis,
    angle: { pitch: 0.62 },
    answer: 'Orbis, the circle. Facing every way.',
  },
  {
    words: ['three lines', 'lines', 'triplex acies', 'line up'],
    form: threeLines,
    angle: { pitch: 0.56, yaw: 0.12 },
    answer: 'Triplex acies. Veterans at the back.',
  },
  {
    words: ['at ease', 'rest', 'dismiss', 'dismissed', 'stand down', 'break ranks', 'scatter'],
    form: (shape) => atEase(shape * 0.6),
    angle: { pitch: 0.5 },
    answer: 'At ease. They have earned it.',
  },
];

const RESET = ['form up', 'fall in', 'attention', 'legion', 'reset'];

export type Reply = { kind: 'known'; order: Order } | { kind: 'spell' } | { kind: 'reset' };

export function read(text: string): Reply {
  const said = text.trim().toLowerCase().replace(/[.!]+$/, '').replace(/\s+/g, ' ');
  if (RESET.includes(said)) return { kind: 'reset' };
  const order = KNOWN.find((o) => o.words.includes(said));
  return order ? { kind: 'known', order } : { kind: 'spell' };
}
