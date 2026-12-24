import type { View } from './engine';

/** A rectangle of the screen, in half screens: (0, 0) is the middle, (1, 1) the top right. */
export interface Region {
  cx: number; cy: number; w: number; h: number;
  /** Set when words share the screen, to draw mist behind them. */
  veil?: number;
}

export interface Box { x0: number; x1: number; z0: number; z1: number }

export interface Angle {
  pitch: number;
  yaw?: number;
  fov?: number;
  /** Height of whatever stands in the box, in metres. */
  tall?: number;
  /** Mist, as multiples of the camera's distance. */
  mist?: [number, number];
}

/** Place the camera as close as it can be while the box still fits inside the region. */
export function frame(box: Box, aspect: number, region: Region, angle: Angle): View {
  const { pitch, yaw = 0, fov = 0.6, tall = 2.1, mist = [1.25, 3.4] } = angle;
  const x = (box.x0 + box.x1) / 2, z = (box.z0 + box.z1) / 2, y = tall / 2;
  const cp = Math.cos(pitch), sp = Math.sin(pitch), cy = Math.cos(yaw), sy = Math.sin(yaw);
  const right = [cy, 0, -sy], up = [-sy * sp, cp, -cy * sp], back = [sy * cp, sp, cy * cp];
  const tan = Math.tan(fov / 2);

  const spread = (dist: number) => {
    let l = Infinity, r = -Infinity, b = Infinity, t = -Infinity;
    for (const px of [box.x0, box.x1]) for (const py of [0, tall]) for (const pz of [box.z0, box.z1]) {
      const v = [px - x, py - y, pz - z];
      const dot = (a: number[]) => a[0] * v[0] + a[1] * v[1] + a[2] * v[2];
      const depth = dist - dot(back);
      if (depth < 0.2) return null;
      const sx = dot(right) / (depth * tan * aspect), sy2 = dot(up) / (depth * tan);
      l = Math.min(l, sx); r = Math.max(r, sx); b = Math.min(b, sy2); t = Math.max(t, sy2);
    }
    return { l, r, b, t };
  };

  let lo = 0.5, hi = 900;
  for (let i = 0; i < 40; i++) {
    const mid = (lo + hi) / 2;
    const s = spread(mid);
    if (s && s.r - s.l <= region.w * 2 && s.t - s.b <= region.h * 2) hi = mid; else lo = mid;
  }
  const s = spread(hi)!;
  return {
    x, y, z, dist: hi, pitch, yaw, fov,
    sx: region.cx - (s.l + s.r) / 2,
    sy: region.cy - (s.b + s.t) / 2,
    near: hi * mist[0], far: hi * mist[1],
    veil: region.veil ?? 0,
  };
}
