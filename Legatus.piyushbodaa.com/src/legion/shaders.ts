/** All motion happens here: the CPU only says where each soldier starts, ends and when. */

const COMMON = /* glsl */ `
vec3 toLinear(vec3 c) { return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c)); }
vec3 toScreen(vec3 c) { return mix(c * 12.92, 1.055 * pow(max(c, 0.0), vec3(1.0 / 2.4)) - 0.055, step(0.0031308, c)); }
float hash(vec2 p) { p = fract(p * vec2(123.34, 456.21)); p += dot(p, p + 45.32); return fract(p.x * p.y); }
// Under half a step of noise hides the bands in a long, faint gradient and leaves flat colour exact.
vec4 finish(vec3 c) { return vec4(toScreen(c) + (hash(gl_FragCoord.xy * 0.71) - 0.5) * 0.96 / 255.0, 1.0); }

// Mist over the column of words: solid left of x, clear right of y, both in pixels. z is its strength.
uniform vec3 uVeil;
float veil(float x) { return (1.0 - smoothstep(uVeil.x, uVeil.y, x)) * uVeil.z; }
`;

export const SOLDIER_VERTEX = /* glsl */ `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNor;
layout(location = 2) in vec3 aPart;   // part id, u, v
layout(location = 3) in vec4 iFrom;   // x, z, face, pose
layout(location = 4) in vec4 iTo;
layout(location = 5) in vec4 iMix;    // roof from, roof to, mist from, mist to
layout(location = 6) in vec4 iMeta;   // delay, duration, seed, unused
layout(location = 7) in vec4 iTint;   // tint from, tint to

uniform mat4 uCamera;
uniform vec3 uEye;
uniform vec3 uSun;
uniform float uTime;
uniform float uPaint;                 // progress of a colour change, 0 to 1
uniform float uWind;
uniform vec4 uPointer;                // x, z, radius, strength
uniform float uShadow;
uniform float uWidth;                 // of the picture, in pixels
uniform vec3 uTints[4];

out vec3 vNor;
out vec3 vWorld;
out vec3 vPart;
out vec3 vTint;
out float vMist;
out float vSeed;
out float vFoot;                      // where he stands, in pixels from the left

mat2 turn(float a) { float c = cos(a), s = sin(a); return mat2(c, s, -s, c); }

void main() {
  float part = aPart.x;
  float seed = iMeta.z;
  float t = clamp((uTime - iMeta.x) / iMeta.y, 0.0, 1.0);
  float e = t * t * (3.0 - 2.0 * t);
  vec2 travel = iTo.xy - iFrom.xy;
  float far = length(travel);
  float walks = step(0.35, far);
  float moving = walks * smoothstep(0.0, 0.1, t) * (1.0 - smoothstep(0.86, 1.0, t));

  // Pose changes happen on arrival when marching, or straight away when standing still.
  float settle = mix(e, smoothstep(0.78, 1.0, t), walks);
  float rise = mix(e, smoothstep(0.0, 0.14, t), walks);
  float pose = mix(iFrom.w, iTo.w, settle);
  pose = max(pose, walks * rise * (1.0 - smoothstep(0.8, 1.0, t)));
  float roof = mix(iMix.x * (1.0 - mix(e, smoothstep(0.0, 0.16, t), walks)), iMix.y, settle);
  if (walks < 0.5) roof = mix(iMix.x, iMix.y, e);
  float mist = mix(iMix.z, iMix.w, e);
  vec2 spot = mix(iFrom.xy, iTo.xy, e);

  // Which way he faces: start, then the line of march, then the new front, then the pointer.
  vec2 a = vec2(sin(iFrom.z), cos(iFrom.z));
  vec2 b = vec2(sin(iTo.z), cos(iTo.z));
  vec2 look = normalize(mix(a, b, walks > 0.5 ? smoothstep(0.8, 1.0, t) : e) + vec2(0.0, 1e-4));
  look = normalize(mix(look, travel / max(far, 1e-3), moving * 0.96) + vec2(1e-5));
  vec2 toPointer = uPointer.xy - spot;
  float notice = uPointer.w * smoothstep(uPointer.z, uPointer.z * 0.15, length(toPointer)) * (1.0 - moving);
  look = normalize(mix(look, normalize(toPointer + vec2(1e-4)), notice * (1.0 - roof) * 0.92) + vec2(1e-5));
  roof *= 1.0 - notice * 0.3;

  float kneel = smoothstep(0.0, 0.6, pose);
  float stand = smoothstep(0.6, 1.0, pose);
  float step_ = uTime * 11.0 + seed * 6.283;
  float sway = sin(uTime * 1.1 + spot.x * 0.12 + seed * 2.0) * 0.012 * uWind;

  vec3 p = aPos;
  vec3 n = aNor;
  float scale = 1.0 + (seed - 0.5) * 0.09;

  if (part < 2.5) {                                   // shield
    float pitch = mix(mix(-1.5, -0.2, kneel), -0.07, stand) + sway;
    float lift = mix(mix(0.08, 0.57, kneel), 0.82, stand);
    float ahead = mix(mix(0.1, 0.4, kneel), 0.38, stand);
    pitch = mix(pitch, -1.38 + (seed - 0.5) * 0.16, roof);
    lift = mix(lift, 1.86 + (seed - 0.5) * 0.05, roof);
    ahead = mix(ahead, 0.04, roof);
    mat2 r = turn(pitch);
    p.yz = r * p.yz; n.yz = r * n.yz;
    p += vec3(0.0, lift + abs(sin(step_)) * 0.05 * moving, ahead);
  } else if (part < 3.5 || part > 8.5) {              // helmet, and the centurion's crest
    p += vec3(0.0, mix(mix(0.17, 1.13, kneel), 1.67, stand) - roof * 0.1 + abs(sin(step_)) * 0.05 * moving, mix(-0.62, 0.0, kneel));
    if (part > 8.5) p *= smoothstep(0.0, 0.4, pose);
  } else if (part < 4.5) {                            // torso
    float lo = mix(mix(0.03, 0.34, kneel), 0.8, stand), hi = mix(mix(0.2, 0.98, kneel), 1.52, stand);
    p.y = mix(lo, hi, p.y);
    p.z += mix(-0.25, 0.0, kneel);
  } else if (part < 5.5) {                            // legs
    float hip = mix(mix(0.05, 0.4, kneel), 0.86, stand);
    p.z += sin(step_ + step(0.0, p.x) * 3.1416) * 0.24 * (1.0 - p.y) * moving;
    p.y *= hip;
  } else if (part < 6.5) {                            // spear
    float along = p.y * 2.15;
    float lean = mix(mix(-1.52, 0.72, kneel), 0.035, stand) + sway * 0.8 - moving * 0.35;
    float wide = max(0.013, distance(uEye.xz, spot) * 0.00042) * (1.0 - roof) * mix(0.0, 1.0, kneel);
    p = vec3(0.43 + p.x * wide, 0.0, p.z * wide);
    p.y += cos(lean) * along; p.z += sin(lean) * along - mix(0.0, 0.35, 1.0 - stand);
    p.y = max(p.y, 0.02);
  } else {                                            // the standard
    float wave = uTime * 3.2 + spot.x * 0.35 + aPart.y * 3.4;
    if (part > 7.5) {
      float loose = aPart.z * aPart.z;
      p.z += (sin(wave) * 0.09 + 0.05) * loose * (0.35 + uWind);
      n = normalize(vec3(-cos(wave) * 0.55 * loose, 0.12, 1.0));
    } else if (aPart.y < 0.5) {
      p.y *= 3.05;
      p.xz *= max(1.0, distance(uEye.xz, spot) * 0.022);
    }
    p.x += 0.46;
    p.y += 0.12;
    p.z -= 0.1;
    p *= smoothstep(0.0, 0.7, pose);
  }

  p *= scale * (1.0 - smoothstep(0.86, 1.0, mist));
  // look = (sin, cos) of the facing angle
  p.xz = vec2(p.x * look.y + p.z * look.x, -p.x * look.x + p.z * look.y);
  n.xz = vec2(n.x * look.y + n.z * look.x, -n.x * look.x + n.z * look.y);

  vec3 world = vec3(p.x + spot.x, p.y, p.z + spot.y);
  if (uShadow > 0.5) {
    world.xz -= uSun.xz / uSun.y * world.y;
    world.y = 0.0;
  }

  int from = int(iTint.x + 0.5), to = int(iTint.y + 0.5);
  vTint = mix(uTints[from], uTints[to], uPaint);
  vNor = n;
  vWorld = world;
  vPart = aPart;
  vMist = mist;
  vSeed = seed;
  vec4 foot = uCamera * vec4(spot.x, 0.0, spot.y, 1.0);
  vFoot = foot.w > 0.1 ? (foot.x / foot.w * 0.5 + 0.5) * uWidth : 1e5;
  gl_Position = uCamera * vec4(world, 1.0);
}`;

export const SOLDIER_FRAGMENT = /* glsl */ `#version 300 es
precision highp float;
in vec3 vNor;
in vec3 vWorld;
in vec3 vPart;
in vec3 vTint;
in float vMist;
in float vSeed;
in float vFoot;
uniform vec3 uEye;
uniform vec3 uSun;
uniform vec3 uField;                  // background colour, linear
uniform vec3 uShade;                  // shadow colour, linear
uniform vec2 uFog;                    // where the mist begins and ends, metres from the eye
uniform float uShadow;
uniform vec3 uTints[4];
out vec4 colour;
${COMMON}

float band(float d, float w) { float a = fwidth(d) + 1e-4; return 1.0 - smoothstep(w - a, w + a, abs(d)); }
float fill(float d) { float a = fwidth(d) + 1e-4; return 1.0 - smoothstep(-a, a, d); }

/* Shield paint: a border, thunderbolts above and below the boss, and wings to each side. */
float emblem(vec2 p) {
  vec2 q = abs(p);
  float m = band(max(q.x - 0.29, q.y - 0.475), 0.011) * step(q.x, 0.31) * step(q.y, 0.495);
  float shaft = band(p.x, 0.0095) * step(0.13, q.y) * step(q.y, 0.36);
  float head = fill(max(q.x - (0.43 - q.y) * 0.62, 0.355 - q.y));
  float zig = band(q.x - 0.055 - abs(fract(q.y * 9.0) - 0.5) * 0.05, 0.0085) * step(0.17, q.y) * step(q.y, 0.35);
  float w = 0.0;
  for (int i = 0; i < 3; i++) {
    float r = 0.165 + float(i) * 0.052;
    float reach = 0.30 - float(i) * 0.055;
    w = max(w, band(length(vec2(q.x * 0.92, q.y - 0.02)) - r, 0.0105) * step(q.y, reach) * step(0.03, q.y) * step(q.x, 0.255));
  }
  return max(max(m, max(shaft, head)), max(zig, w));
}

void main() {
  float d = distance(vWorld, uEye);
  float fog = smoothstep(uFog.x, uFog.y, d);
  fog = max(fog, smoothstep(0.0, 0.9, vMist));
  // Shadows and spears reach to the right, so they fade with the man they belong to.
  fog = 1.0 - (1.0 - fog) * (1.0 - veil(min(gl_FragCoord.x, vFoot)));

  if (uShadow > 0.5) {
    colour = finish(mix(uShade, uField, min(1.0, fog * 1.06)));
    return;
  }

  vec3 n = normalize(vNor) * (gl_FrontFacing ? 1.0 : -1.0);
  vec3 eye = normalize(uEye - vWorld);
  float part = vPart.x;
  vec3 base = vec3(0.2);
  float metal = 0.0;
  if (part < 0.5) {
    vec2 uv = vPart.yz;
    base = vTint * (0.92 + vSeed * 0.16);
    float near = 1.0 - smoothstep(26.0, 62.0, d);
    float light = dot(vTint, vec3(0.3, 0.6, 0.1));
    vec3 paint = light > 0.35 ? uTints[0] : uTints[1];
    base = mix(base, paint, emblem(uv) * near * 0.94);
    float r = length(uv);
    float boss = fill(r - 0.088);
    float plate = fill(max(abs(uv.x) - 0.15, abs(uv.y) - 0.07));
    if (max(boss, plate) > 0.01) {
      base = mix(base, vec3(0.55, 0.47, 0.33), max(plate, boss) * mix(0.35, 1.0, near));
      vec3 side = normalize(cross(vec3(0.0, 1.0, 0.0), n));
      vec3 dome = normalize(n + (side * uv.x + vec3(0.0, uv.y, 0.0)) * 9.0);
      n = normalize(mix(n, dome, boss));
      metal = max(boss, plate * 0.7);
    }
  } else if (part < 1.5) base = vec3(0.20, 0.115, 0.065);
  else if (part < 2.5) { base = vec3(0.50, 0.40, 0.25); metal = 0.5; }
  else if (part < 3.5) {
    float side = abs(vPart.y), up_ = vPart.z;                        // angle around, angle up
    float open_ = side < 2.9 ? fill(max(side - 0.62, up_ - 0.16)) : 0.0;
    float brow = band(up_ - 0.24, 0.075) * step(side, 1.25);
    base = mix(vec3(0.34, 0.325, 0.30), vec3(0.62, 0.43, 0.17), brow);
    vec3 skin = mix(vec3(0.17, 0.085, 0.05), vec3(0.52, 0.31, 0.20), fract(vSeed * 7.3));
    base = mix(base, skin * 0.72, open_);
    metal = 1.0 - open_;
  }
  else if (part < 4.5) {
    float bands = band(fract(vPart.z * 5.2) - 0.5, 0.09) * (1.0 - smoothstep(20.0, 45.0, d));
    base = mix(vec3(0.17, 0.175, 0.185), vec3(0.05, 0.05, 0.055), bands);
    if (vPart.z < 0.16) base = uTints[0] * 0.45;
    metal = 0.75 * (1.0 - bands);
  }
  else if (part < 5.5) base = vec3(0.21, 0.115, 0.075);
  else if (part < 6.5) { base = mix(vec3(0.13, 0.085, 0.055), vec3(0.42), step(0.66, vPart.z)); }
  else if (part < 7.5) { base = vec3(0.17, 0.12, 0.08); }
  else if (part < 8.5) {
    base = uTints[0] * 1.06;
    float edge = min(min(vPart.y, 1.0 - vPart.y), 1.0 - vPart.z);
    base = mix(base, vec3(0.78, 0.50, 0.16), 1.0 - smoothstep(0.05, 0.075, edge));
  } else base = uTints[0] * 1.1;

  float sun = max(dot(n, uSun), 0.0);
  float sky = 0.5 + 0.5 * n.y;
  float low = mix(0.42, 1.0, smoothstep(0.0, 1.25, vWorld.y));      // darker near the crowded ground
  vec3 lit = base * (vec3(1.16, 1.07, 0.94) * sun * 1.18 + mix(vec3(0.20, 0.215, 0.235), vec3(0.52, 0.57, 0.62), sky) * low);
  vec3 h = normalize(uSun + eye);
  lit += metal * vec3(1.0, 0.94, 0.82) * pow(max(dot(n, h), 0.0), 26.0) * 0.85;
  if (part < 0.5) lit += vec3(0.055) * pow(max(dot(n, h), 0.0), 14.0);

  colour = finish(mix(lit, uField, fog));
}`;

export const GROUND_VERTEX = /* glsl */ `#version 300 es
precision highp float;
uniform mat4 uCamera;
uniform vec3 uEye;
uniform vec2 uFog;
out vec2 vSpot;
void main() {
  vec2 c = vec2(gl_VertexID & 1, (gl_VertexID >> 1) & 1) * 2.0 - 1.0;
  vSpot = uEye.xz + c * uFog.y;       // the edge is always lost in the mist
  gl_Position = uCamera * vec4(vSpot.x, 0.0, vSpot.y, 1.0);
}`;

export const GROUND_FRAGMENT = /* glsl */ `#version 300 es
precision highp float;
in vec2 vSpot;
uniform vec3 uEye;
uniform vec3 uField;
uniform vec3 uGround;
uniform vec2 uFog;
out vec4 colour;
${COMMON}
float noise(vec2 p) {
  vec2 i = floor(p), f = fract(p); f = f * f * (3.0 - 2.0 * f);
  return mix(mix(hash(i), hash(i + vec2(1, 0)), f.x), mix(hash(i + vec2(0, 1)), hash(i + vec2(1, 1)), f.x), f.y);
}
void main() {
  float d = distance(vec3(vSpot.x, 0.0, vSpot.y), uEye);
  float fog = smoothstep(uFog.x * 0.55, uFog.y * 0.92, d);
  fog = 1.0 - (1.0 - fog) * (1.0 - veil(gl_FragCoord.x));
  // Trodden frost close by, evening out with distance so it never looks like cloud from above.
  float grain = noise(vSpot * 0.9) * 0.45 + noise(vSpot * 3.7) * 0.35 + noise(vSpot * 13.0) * 0.2;
  float frost = mix(smoothstep(0.2, 0.8, grain) * 0.7, 0.35, smoothstep(12.0, 70.0, d));
  colour = finish(mix(mix(uGround, uField, frost), uField, fog));
}`;
