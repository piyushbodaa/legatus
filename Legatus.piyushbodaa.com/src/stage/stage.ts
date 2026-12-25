/** Connects the page to the legion: scrolling moves it from scene to scene, and visitors can give it orders. */
import { Legion, type View } from '../legion/engine';
import { frame, type Angle, type Box, type Region } from '../legion/camera';
import * as F from '../legion/formations';
import { spell } from '../legion/lettering';
import { read } from './orders';

const root = document.documentElement;
const canvas = document.querySelector<HTMLCanvasElement>('#field')!;
const steps = [...document.querySelectorAll<HTMLElement>('[data-scene]')];
const panel = document.querySelector<HTMLElement>('.panel')!;
const hero = document.querySelector<HTMLElement>('.hero')!;
const h1 = hero.querySelector<HTMLElement>('h1')!;
const aside = hero.querySelector<HTMLElement>('.aside')!;
const form = hero.querySelector<HTMLFormElement>('.orders')!;
const labels = document.querySelector<HTMLElement>('.labels')!;
const still = matchMedia('(prefers-reduced-motion: reduce)').matches;
const touch = matchMedia('(pointer: coarse)').matches;
/** Must match the media query in Step.astro. */
const stacked = matchMedia('(max-width: 699px), (max-aspect-ratio: 1/1)');

function begin() {
  const token = (name: string) => getComputedStyle(root).getPropertyValue(`--${name}`).trim();
  const palette = {
    field: token('field'), ground: token('ground'), shade: token('shade'),
    red: token('red'), bone: token('bone'), ink: token('ink'), ochre: token('ochre'),
  };
  const legion = new Legion(canvas, palette, opening(), { still, detail: touch ? 'medium' : 'high' });

  form.hidden = false;

  /* -------------------------------------------------------------------------------- framing */

  /** The part of the screen left for the legion while the words sit beside or below it. */
  function beside(): Region {
    if (stacked.matches) return { cx: 0, cy: 0.42, w: 0.88, h: 0.4 };
    const left = (legion.column / innerWidth) * 2 - 1 + 0.07;
    return { cx: (left + 0.94) / 2, cy: -0.02, w: (0.94 - left) / 2, h: 0.76, veil: 1 };
  }
  /** The same, letting the scene run off the edge of the screen. */
  function beyond(): Region {
    const r = beside();
    return stacked.matches ? { ...r, w: 1.05 } : { ...r, cx: r.cx + 0.13, cy: -0.08, w: r.w + 0.15 };
  }
  /** The space between the header and the order bar. */
  function stage(): Region {
    const top = 84, bottom = form.offsetTop - 28, height = canvas.clientHeight;
    return { cx: 0, cy: 1 - (top + bottom) / height, w: stacked.matches ? 0.9 : 0.84, h: (bottom - top) / height };
  }
  const measure = () => { legion.column = panel.getBoundingClientRect().right; };

  const fit = (box: Box, region: Region, angle: Angle) => frame(box, legion.aspect, region, angle);
  const around = (u: F.Unit, pad = 0): Box => ({ x0: u.x - u.hw - pad, x1: u.x + u.hw + pad, z0: u.z - u.hd - pad, z1: u.z + u.hd + pad });

  /* ----------------------------------------------------------------------------- formations */

  const close = F.orderOfBattle(F.CLOSE);
  const open = F.orderOfBattle(F.OPEN);

  // The chain of command narrows to one soldier: third cohort, the century in the middle of its
  // front row, the front tent on the right, and the second man along.
  const cohort = open.cohorts[2];
  const century = open.centuries.find((c) => c.first === cohort.first + 80)!;
  const tent = open.tents.find((t) => t.first === century.first + 8)!;
  const chosen = tent.first + 1;
  const stride = 2.1;
  const one: F.Unit = {
    x: open.slots[chosen * F.SLOT], z: open.slots[chosen * F.SLOT + 1] + stride, hw: 0.45, hd: 0.4, first: chosen, count: 1,
  };
  const overhead = F.vary(close, (slot) => { slot[4] = 1; });
  const forward = F.vary(open, (slot, i) => { if (i === chosen) slot[1] += stride; });
  const lines = [F.escalation(1), F.escalation(2), F.escalation(3)];
  const report = F.strengthReport();
  let name: F.Formation | undefined;

  let formation: F.Formation | undefined;
  function march(f: F.Formation, options?: Parameters<Legion['march']>[1]) {
    if (formation === f) return;
    formation = f;
    legion.march(f, options);
  }
  /** Pick one unit out in red and leave everyone else in plain shields. */
  const single = (u?: F.Unit) =>
    legion.paint((slot) => (!u || (slot >= u.first && slot < u.first + u.count) ? F.Tint.red : F.Tint.bone));

  /* --------------------------------------------------------------------------------- scenes */

  /** What the last order asked for. Kept so the view can be worked out again if the window changes. */
  let ordered: { formation: F.Formation; angle: Angle } | null = null;

  /** Each scene sends the legion where it should be and returns the view of it. */
  const scenes: Record<string, () => View> = {
    hero: () => {
      if (ordered) return fit(F.bounds(ordered.formation), stage(), ordered.angle);
      march(close);
      single();
      return opening();
    },
    legion: () => {
      march(close);
      single();
      return fit(F.bounds(close), beyond(), stacked.matches ? { pitch: 0.42, yaw: -0.95 } : { pitch: 0.26, yaw: -0.6 });
    },
    plan: () => {
      march(overhead, { stagger: 1.1 });
      single();
      return fit(F.bounds(close), beside(), { pitch: 1 });
    },
    cohort: () => {
      march(open);
      single(cohort);
      return fit(around(cohort), beside(), { pitch: 0.62 });
    },
    century: () => {
      march(open);
      single(century);
      const region = beside();
      return fit(around(century), { ...region, cx: region.cx + 0.03, w: region.w - 0.03 }, { pitch: 0.4, yaw: 0.2 });
    },
    tent: () => {
      march(open);
      single(tent);
      return fit(around(tent, 0.4), beside(), { pitch: 0.24, yaw: -0.3 });
    },
    soldier: () => {
      march(forward);
      single(one);
      return fit(around(one), { ...beside(), h: stacked.matches ? 0.4 : 0.68 }, { pitch: 0.12, yaw: -0.42, mist: [1.2, 3.2] });
    },
    lines: () => {
      march(lines[0]);
      const half = stacked.matches ? 26 : 41;
      return fit({ x0: -3 - half, x1: half - 3, z0: -24, z1: 16 }, beyond(), { pitch: 0.42, yaw: 0.3 });
    },
    hastati: () => send(0, 7.35),
    principes: () => send(1, -7.35),
    triarii: () => send(2, 7.35),
    report: () => {
      march(report);
      return fit(F.bounds(report), beside(), { pitch: 0.6, yaw: -0.12 });
    },
    name: () => {
      name ??= spell('Legatus', 2.4);
      march(name, { stagger: 0.9 });
      const region = stacked.matches ? { cx: 0, cy: 0.42, w: 0.9, h: 0.5 } : { cx: 0, cy: 0.26, w: 0.84, h: 0.6 };
      return fit(F.bounds(name), region, { pitch: 0.95 });
    },
  };

  /** Commit a line of the triplex acies and watch the block that has stepped up at x. */
  function send(line: number, x: number) {
    march(lines[line], { stagger: 0.5 });
    const region = beside();
    return fit({ x0: x - 9, x1: x + 9, z0: 5, z1: 15.5 }, { ...region, cy: region.cy - 0.16 }, { pitch: 0.3, yaw: 0.24, mist: [1.6, 4.6] });
  }

  let scene = '';
  function follow() {
    const line = innerHeight * (stacked.matches ? 0.5 : 0.55);
    const here = steps.findLast((s) => s.getBoundingClientRect().top <= line) ?? steps[0];
    const next = here.dataset.scene!;
    if (next === scene) return;
    if (scene === 'hero') clear();
    scene = next;
    labels.classList.toggle('shown', scene === 'report');
    legion.look(scenes[scene](), 1.7);
    legion.stir();
  }

  let queued = false;
  addEventListener('scroll', () => {
    if (queued) return;
    queued = true;
    requestAnimationFrame(() => { queued = false; follow(); });
  }, { passive: true });

  new ResizeObserver(() => {
    measure();
    legion.resize();
    if (scene) legion.look(scenes[scene](), 0.3);
  }).observe(canvas);

  // Labels stay pinned to their groups while the camera moves.
  const tags = [...labels.querySelectorAll<HTMLElement>('[data-label]')].map((el) => ({ el, unit: report.groups[el.dataset.label!] }));
  legion.onFrame(() => {
    if (scene !== 'report') return;
    for (const { el, unit } of tags) {
      const p = legion.project(unit.x, 0, unit.z + unit.hd + 1.7);
      el.style.transform = `translate(${p.x.toFixed(1)}px, ${p.y.toFixed(1)}px) translate(-50%, -20%)`;
    }
  });

  /* --------------------------------------------------------------------------------- orders */

  const input = form.querySelector<HTMLInputElement>('input')!;
  const answer = form.querySelector<HTMLElement>('.answer')!;
  const reset = form.querySelector<HTMLButtonElement>('.reset')!;
  const invitation = answer.textContent!;

  function clear() {
    ordered = null;
    hero.classList.remove('performing');
    aside.inert = false;
    reset.hidden = true;
    answer.textContent = invitation;
  }

  function give(text: string) {
    const reply = read(text);
    if (reply.kind === 'reset') {
      clear();
      input.value = '';
    } else {
      const { w, h } = stage();
      const shape = legion.aspect * (w / h);
      const known = reply.kind === 'known' ? reply.order : null;
      const f = known ? known.form(shape) : spell(text.trim(), shape * 1.15);
      if (f.count === 0) {
        answer.textContent = 'They could not read that. Try letters or numbers.';
        return;
      }
      ordered = { formation: f, angle: known?.angle ?? { pitch: 0.98 } };
      march(f);
      hero.classList.add('performing');
      aside.inert = !stacked.matches;
      reset.hidden = false;
      answer.textContent = known?.answer ?? `All 5,120, spelling “${text.trim()}”.`;
    }
    scrollTo({ top: 0, behavior: still ? 'auto' : 'smooth' });
    legion.look(scenes.hero(), 2.1);
    legion.stir();
  }

  form.addEventListener('submit', (e) => {
    e.preventDefault();
    if (!input.value.trim()) input.value = input.placeholder;
    if (touch) input.blur();
    give(input.value);
  });
  form.addEventListener('click', (e) => {
    const button = (e.target as HTMLElement).closest<HTMLElement>('[data-order]');
    if (!button) return;
    input.value = button.dataset.order!;
    give(input.value);
    if (button === reset) input.focus({ preventScroll: true });
  });

  /* -------------------------------------------------------------------------------- pointer */

  let lift = 0;
  const notice = (e: PointerEvent) => {
    legion.notice({ x: e.clientX, y: e.clientY });
    clearTimeout(lift);
    if (e.pointerType === 'touch') lift = window.setTimeout(() => legion.notice(null), 1600);
  };
  addEventListener('pointermove', (e) => { if (e.pointerType !== 'touch') notice(e); }, { passive: true });
  addEventListener('pointerdown', notice, { passive: true });
  root.addEventListener('pointerleave', () => legion.notice(null));
  document.addEventListener('visibilitychange', () => legion.pause(document.hidden));
  canvas.addEventListener('webglcontextlost', () => {
    root.dataset.field = 'picture';
    legion.pause(true);
    clear();
    form.hidden = true;
    labels.classList.remove('shown');
  });

  /* -------------------------------------------------------------------------------- curtain */

  // The legion starts flat on the ground and rises, front rank first.
  measure();
  legion.march(F.vary(close, (slot) => { slot[3] = 0; }), { instant: true });
  legion.look(opening(), 0.001);
  canvas.classList.add('ready');
  document.fonts.load('40px "Legatus Rustica"').finally(() => setTimeout(() => {
    follow();
    legion.stir(8);
  }, still ? 0 : 350));
}

/** The opening view: standing in front of the legion, with its furthest ranks just below the headline. */
function opening(): View {
  const tall = stacked.matches;
  const words = tall ? [h1] : [h1, aside];
  const line = (Math.max(...words.map((el) => el.offsetTop + el.offsetHeight)) + 26) / canvas.clientHeight;
  // Where the furthest ranks would be, as a share of the height, if the picture were not moved.
  const rest = tall ? 0.29 : 0.203;
  const sy = 2 * (rest - Math.min(line, 0.68));
  return tall
    ? { x: 0, y: 1.2, z: 31, dist: 21, pitch: 0.2, yaw: 0, fov: 0.78, sx: 0, sy, near: 26, far: 110, veil: 0 }
    : { x: 0, y: 1.2, z: 33, dist: 17, pitch: 0.2, yaw: 0, fov: 0.62, sx: 0, sy, near: 24, far: 120, veil: 0 };
}

try {
  begin();
} catch (error) {
  console.warn('The legion could not be drawn on this device, so a picture is shown instead.', error);
  root.dataset.field = 'picture';
}
