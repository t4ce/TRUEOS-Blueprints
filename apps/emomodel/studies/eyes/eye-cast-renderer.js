"use strict";

const eyeRimAccents = {
  off: null,
  pink: { color: "#f5a9bd", strength: .60 },
  white: { color: "#ffffff", strength: .48 },
};

async function createEyeCastRenderer(canvas, assets) {
  const tileSize = 128;
  const irisSize = 96;
  const irisMargin = (tileSize - irisSize) / 2;
  const pupilScale = irisSize / 512;
  const atlasWidth = 3 * tileSize;
  const maxHighlights = 3;
  const unit = .014;
  const focusY = 1.372;
  const focusZ = -.055;
  const withCornerRim = assets.eyeRimTint === "corners";
  const withEyeRim = assets.eyeRimTint === true || withCornerRim;
  const withBlink = Boolean(assets.blink);
  const rimLineWidth = .00042;
  const rimLineFeather = .00018;
  const rimLineDistanceLimit = .001;
  const anchors = [[1239, 1252, 1292, 1198, 1223], [1109, 1226, 1190, 1131, 1255]];
  const gl = canvas.getContext("webgl2", { alpha: false, antialias: true, preserveDrawingBuffer: true });
  if (!gl) throw new Error("This preview requires WebGL 2.");

  async function bytes(url) {
    const response = await fetch(url);
    if (!response.ok) throw new Error("Could not load eye geometry.");
    return response.arrayBuffer();
  }

  async function image(url) {
    const source = new Image();
    source.src = url;
    await source.decode();
    return source;
  }

  const [model, surfaces, atlas, curves, lashes, cleanAtlas, blink, browBlink] = await Promise.all([
    bytes(assets.model), bytes(assets.surfaces), image(assets.atlas),
    bytes(assets.curves), bytes(assets.lashes),
    assets.cleanAtlas ? image(assets.cleanAtlas) : null,
    withBlink ? bytes(assets.blink) : null,
    withBlink && assets.browBlink ? bytes(assets.browBlink) : null,
  ]);

  function readFace(buffer) {
    const header = new DataView(buffer);
    const jsonLength = header.getUint32(12, true);
    if (header.getUint32(0, true) !== 0x46546c67 || header.getUint32(4, true) !== 2) {
      throw new Error("Invalid avatar GLB.");
    }
    const document = JSON.parse(new TextDecoder().decode(new Uint8Array(buffer, 20, jsonLength)));
    const binary = 28 + jsonLength;
    const face = document.meshes.flatMap(mesh => mesh.primitives).find(primitive =>
      document.materials[primitive.material].name === "N00_000_00_Face_00_SKIN (Instance)");
    if (!face) throw new Error("Missing authored face mesh.");
    function accessor(index, components) {
      const field = document.accessors[index];
      const view = document.bufferViews[field.bufferView];
      const start = binary + (view.byteOffset || 0) + (field.byteOffset || 0);
      const short = field.componentType === 5123;
      const floating = field.componentType === 5126;
      const width = short ? 2 : 4;
      const stride = view.byteStride || width * components;
      const data = floating ? new Float32Array(field.count * components) : new Uint32Array(field.count * components);
      for (let i = 0; i < field.count; i += 1) {
        for (let component = 0; component < components; component += 1) {
          const offset = start + i * stride + component * width;
          data[i * components + component] = floating ? header.getFloat32(offset, true)
            : short ? header.getUint16(offset, true) : header.getUint32(offset, true);
        }
      }
      return data;
    }
    return {
      positions: accessor(face.attributes.POSITION, 3),
      normals: accessor(face.attributes.NORMAL, 3),
      indices: accessor(face.indices, 1),
    };
  }

  function readBlink(buffer, vertexCount) {
    const data = new DataView(buffer);
    const stride = 16;
    if (data.byteLength % stride !== 0) throw new Error("Invalid face blink extent.");
    const deltas = new Float32Array(vertexCount * 3);
    for (let offset = 0; offset < data.byteLength; offset += stride) {
      const vertex = data.getUint32(offset, true);
      if (vertex >= vertexCount) throw new Error("Invalid face blink vertex.");
      for (let axis = 0; axis < 3; axis += 1) {
        deltas[vertex * 3 + axis] = data.getFloat32(offset + 4 + axis * 4, true);
      }
    }
    if (!deltas.every(Number.isFinite)) throw new Error("Nonfinite face blink displacement.");
    return deltas;
  }

  function readEyeRims({ positions, indices }) {
    const vertexCount = positions.length / 3;
    const point = index => positions.subarray(3 * index, 3 * index + 3);
    const owner = new Int32Array(vertexCount).fill(-1);
    const welds = new Map();
    for (const index of indices) {
      if (owner[index] >= 0) continue;
      const key = Array.from(point(index), axis => {
        const microns = Math.fround(axis * 1_000_000);
        return Math.sign(microns) * Math.round(Math.abs(microns));
      }).join(",");
      if (!welds.has(key)) welds.set(key, index);
      owner[index] = welds.get(key);
    }
    const edgeUses = new Map();
    for (let i = 0; i < indices.length; i += 3) {
      const [a, b, c] = [indices[i], indices[i + 1], indices[i + 2]].map(index => owner[index]);
      if (a === b || b === c || c === a) continue;
      for (const [from, to] of [[a, b], [b, c], [c, a]]) {
        const key = Math.min(from, to) * vertexCount + Math.max(from, to);
        edgeUses.set(key, (edgeUses.get(key) ?? 0) + 1);
      }
    }
    const neighbors = Array.from({ length: vertexCount }, () => []);
    for (const [key, count] of edgeUses) {
      if (count !== 1) continue;
      const start = Math.floor(key / vertexCount);
      const end = key % vertexCount;
      neighbors[start].push(end);
      neighbors[end].push(start);
    }
    const upperEdges = [];
    const points = [1756, 1763].map((seed, eye) => {
      const first = owner[seed];
      if (first < 0) throw new Error("Missing eye rim seed.");
      let current = first;
      let previous = -1;
      const loop = [];
      do {
        const [a, b] = neighbors[current];
        const position = point(current);
        const next = a === previous ? b : b === previous ? a : Math.min(a, b);
        if (neighbors[current].length !== 2 || loop.length >= vertexCount
            || position[0] * (eye === 0 ? 1 : -1) <= 0 || position[2] >= -.04) {
          throw new Error("Unexpected native eye rim boundary.");
        }
        loop.push(current);
        previous = current;
        current = next;
      } while (current !== first);
      if (loop.length < 3) throw new Error("Incomplete native eye rim boundary.");
      if (!withCornerRim) return loop.map(point);

      const side = eye === 0 ? 1 : -1;
      const across = i => point(loop[i])[0] * side;
      let inner = 0;
      let outer = 0;
      for (let i = 1; i < loop.length; i += 1) {
        if (across(i) < across(inner)) inner = i;
        if (across(i) > across(outer)) outer = i;
      }
      const paths = [1, -1].map(step => {
        const path = [inner];
        let next = inner;
        while (next !== outer) {
          next = (next + step + loop.length) % loop.length;
          path.push(next);
        }
        return path;
      });
      const cornerHeight = point(loop[inner])[1];
      const rise = point(loop[outer])[1] - cornerHeight;
      const span = across(outer) - across(inner);
      const heightAboveChord = path => path.slice(1, -1).reduce((sum, i) => {
        const t = (across(i) - across(inner)) / span;
        return sum + point(loop[i])[1] - (cornerHeight + t * rise);
      }, 0) / (path.length - 2);
      paths.sort((a, b) => heightAboveChord(b) - heightAboveChord(a));
      const [upper, lower] = paths;
      upperEdges.push(upper.length - 1);
      return [...upper, ...lower.slice(1, -1).reverse()].map(i => point(loop[i]));
    });
    const axes = [0, 1, 2];
    return {
      count: points.map(loop => loop.length),
      upperEdges,
      points: new Float32Array(points.flatMap(loop => loop.flatMap(point => Array.from(point)))),
      low: points.flatMap(loop => axes.map(axis => Math.min(...loop.map(point => point[axis])))),
      high: points.flatMap(loop => axes.map(axis => Math.max(...loop.map(point => point[axis])))),
    };
  }

  function readSurfaces(buffer) {
    const data = new DataView(buffer);
    const vertices = 256;
    const indices = 1350;
    const vertexBytes = vertices * 20;
    const stride = vertexBytes + indices * 2;
    if (data.byteLength !== stride * 2) throw new Error("Invalid EyeR/EyeL surface extent.");
    return [0, stride].map(start => ({
      positions: Float32Array.from({ length: vertices * 3 }, (_, i) =>
        data.getFloat32(start + Math.floor(i / 3) * 20 + (i % 3) * 4, true)),
      indices: Uint32Array.from({ length: indices }, (_, i) => data.getUint16(start + vertexBytes + i * 2, true)),
    }));
  }

  function readStrokes(buffer) {
    const data = new DataView(buffer);
    const samples = 13;
    const coordinates = 3;
    const pointBytes = coordinates * 4;
    // Each entry describes one left/right pair in the native curve asset.
    const styles = [
      { layer: "brows", width: 1, color: [42, 32, 61] },
      { layer: "outline", width: .5, color: [135, 106, 91] },
      { layer: "pink", width: 2.5, color: [200, 87, 116] },
      { layer: "black", width: 2.5, color: [0, 0, 0] },
    ];
    // The four lid strokes have blink offsets after the neutral paths.
    const blinkCurves = 4;
    const browPairs = 2;
    if (data.byteLength !== (styles.length * 2 + blinkCurves) * samples * pointBytes) {
      throw new Error("Invalid authored eye stroke extent.");
    }
    if (browBlink && browBlink.byteLength !== browPairs * 2 * samples * pointBytes) {
      throw new Error("Invalid brow blink extent.");
    }
    const browDeltas = browBlink && new DataView(browBlink);

    return styles.map(({ layer, width, color }, pair) => {
      const positions = [];
      const indices = [];
      const blinkDelta = [];
      const isBrow = pair < browPairs;
      const deltas = isBrow ? browDeltas : withBlink ? data : null;
      for (let eye = 0; eye < 2; eye += 1) {
        const start = (pair * 2 + eye) * samples;
        const deltaStart = isBrow ? start : start + (styles.length * 2 - blinkCurves) * samples;
        const points = Array.from({ length: samples }, (_, index) =>
          Array.from({ length: coordinates }, (_, axis) =>
            data.getFloat32((start + index) * pointBytes + axis * 4, true)));
        const distance = [0];
        for (let index = 1; index < samples; index += 1) {
          const [x, y, z] = points[index];
          const [a, b, c] = points[index - 1];
          distance.push(distance[index - 1] + Math.hypot(x - a, y - b, z - c));
        }
        const total = distance[samples - 1];
        const first = positions.length / coordinates;
        for (const [index, [x, y, z]] of points.entries()) {
          const before = points[Math.max(0, index - 1)];
          const after = points[Math.min(samples - 1, index + 1)];
          const sideX = before[1] - after[1];
          const sideY = after[0] - before[0];
          const tangent = Math.hypot(sideX, sideY);
          if (!Number.isFinite(tangent) || tangent === 0 || !Number.isFinite(total)) {
            throw new Error("Invalid authored eye stroke tangent.");
          }
          const tipDistance = Math.min(distance[index], total - distance[index]);
          const t = Math.min(1, tipDistance / .005);
          const span = .00055 + (.0013 - .00055) * t * t * (3 - 2 * t);
          const scale = span * width / (2 * tangent);
          positions.push(x - sideX * scale, y - sideY * scale, z, x + sideX * scale, y + sideY * scale, z);
          if (deltas) {
            const offset = (deltaStart + index) * pointBytes;
            const delta = [0, 1, 2].map(axis => deltas.getFloat32(offset + axis * 4, true));
            blinkDelta.push(...delta, ...delta);
          }
          if (index + 1 < samples) {
            const a = first + index * 2;
            indices.push(a, a + 1, a + 2, a + 2, a + 1, a + 3);
          }
        }
      }
      return {
        positions: new Float32Array(positions),
        indices: new Uint32Array(indices),
        blinkDelta: blinkDelta.length ? new Float32Array(blinkDelta) : undefined,
        color,
        layer,
      };
    });
  }

  function readLashes(buffer, faceBlink) {
    const data = new DataView(buffer);
    const vertexCount = 30;
    const stride = 32;
    if (data.byteLength !== vertexCount * stride) throw new Error("Invalid authored lash extent.");
    const positions = Float32Array.from({ length: vertexCount * 3 }, (_, coordinate) =>
      data.getFloat32(Math.floor(coordinate / 3) * stride + (coordinate % 3) * 4, true));
    if (!positions.every(Number.isFinite)) {
      throw new Error("Nonfinite authored lash positions.");
    }
    const indices = Uint32Array.from({ length: vertexCount }, (_, index) => index);
    const blinkDelta = faceBlink && new Float32Array(vertexCount * 3);
    if (blinkDelta) {
      for (let vertex = 0; vertex < vertexCount; vertex += 1) {
        const offset = vertex * stride;
        const [a, b, c] = [12, 16, 20].map(start => data.getUint32(offset + start, true));
        const u = data.getFloat32(offset + 24, true);
        const v = data.getFloat32(offset + 28, true);
        for (let axis = 0; axis < 3; axis += 1) {
          // The authored offset is fixed. Only the skin mount deforms.
          blinkDelta[vertex * 3 + axis] = faceBlink[a * 3 + axis] * u + faceBlink[b * 3 + axis] * v
            + faceBlink[c * 3 + axis] * (1 - u - v);
        }
      }
      if (!blinkDelta.every(Number.isFinite)) throw new Error("Invalid lash blink attachment.");
    }
    return { positions, indices, blinkDelta, color: [0, 0, 0], layer: "lashes" };
  }

  // Register each iris to the same face landmarks as native playback.
  function eyeMapping(indices, positions, mirror) {
    const point = index => positions.subarray(3 * index, 3 * index + 3);
    const [center, left, right, top, bottom] = indices.map(point);
    const ax = (right[0] - left[0]) * .5 * mirror;
    const ay = (right[1] - left[1]) * .5 * mirror;
    const bx = (bottom[0] - top[0]) * .5;
    const by = (bottom[1] - top[1]) * .5;
    const determinant = ax * by - ay * bx;
    return {
      center,
      toIris: (x, y) => [(x * by - y * bx) / determinant, (y * ax - x * ay) / determinant],
      fromIris: (x, y) => [ax * x + bx * y, ay * x + by * y],
    };
  }

  function prepareAtlas(source) {
    const cellSize = source.naturalHeight;
    if (source.naturalWidth !== 3 * cellSize || cellSize < irisSize) {
      throw new Error("Expected three square Lily iris cells side by side.");
    }
    const scratch = document.createElement("canvas");
    scratch.width = source.naturalWidth;
    scratch.height = source.naturalHeight;
    const context = scratch.getContext("2d", { willReadFrequently: true });
    context.drawImage(source, 0, 0);
    const input = context.getImageData(0, 0, scratch.width, scratch.height).data;
    const backing = assets.eyeSurfaceColor ?? [255, 255, 255];
    const output = new Uint8Array(atlasWidth * tileSize * 4);
    const backingPixel = [...backing, 255];
    for (let pixel = 0; pixel < output.length; pixel += 4) {
      output.set(backingPixel, pixel);
    }
    const styles = [];
    for (let style = 0; style < 3; style += 1) {
      const low = [tileSize, tileSize];
      const high = [0, 0];
      for (let y = 0; y < irisSize; y += 1) {
        const firstRow = Math.floor(y * cellSize / irisSize);
        const lastRow = Math.floor((y + 1) * cellSize / irisSize);
        for (let x = 0; x < irisSize; x += 1) {
          const firstColumn = style * cellSize + Math.floor(x * cellSize / irisSize);
          const lastColumn = style * cellSize + Math.floor((x + 1) * cellSize / irisSize);
          let alpha = 0;
          const color = [0, 0, 0];
          for (let row = firstRow; row < lastRow; row += 1) {
            for (let column = firstColumn; column < lastColumn; column += 1) {
              const pixel = (row * scratch.width + column) * 4;
              const coverage = input[pixel + 3];
              alpha += coverage;
              for (let channel = 0; channel < 3; channel += 1) {
                color[channel] += input[pixel + channel] * coverage;
              }
            }
          }
          const samples = (lastRow - firstRow) * (lastColumn - firstColumn);
          const opaque = samples * 255;
          const pixel = ((y + irisMargin) * atlasWidth + style * tileSize + x + irisMargin) * 4;
          for (let channel = 0; channel < 3; channel += 1) {
            output[pixel + channel] = Math.round((color[channel] + (opaque - alpha) * backing[channel]) / opaque);
          }
          if (alpha >= samples * 160) {
            for (const [axis, value] of [x, y].entries()) {
              low[axis] = Math.min(low[axis], value + irisMargin + .5);
              high[axis] = Math.max(high[axis], value + irisMargin + .5);
            }
          }
        }
      }
      styles.push({
        center: [(low[0] + high[0]) / 2, (low[1] + high[1]) / 2],
        halfHeight: (high[1] - low[1]) / 2,
      });
    }
    return { pixels: output, styles };
  }

  const faceData = readFace(model);
  if (withBlink) faceData.blinkDelta = readBlink(blink, faceData.positions.length / 3);
  const eyeRims = withEyeRim ? readEyeRims(faceData) : null;

  const vertexSource = `#version 300 es
    layout(location = 0) in vec3 aPosition;
    layout(location = 1) in vec3 aNormal;
    layout(location = 2) in vec2 aUv;
    ${withBlink ? `
      layout(location = 3) in vec3 aBlinkDelta;
      uniform float uBlink;
      uniform float uEyeRecess;
    ` : ""}
    uniform mat4 uView;
    uniform vec2 uEyeCenter;
    out vec2 vEye;
    out vec2 vUv;
    out vec3 vNormal;
    ${withEyeRim ? "out vec3 vBindPosition;" : ""}
    void main() {
      vEye = (uEyeCenter - aPosition.xy) / ${unit.toFixed(3)};
      vUv = aUv;
      vNormal = aNormal;
      ${withEyeRim ? "vBindPosition = aPosition;" : ""}
      vec3 position = aPosition;
      ${withBlink ? "position += aBlinkDelta * uBlink + vec3(0.0, 0.0, uEyeRecess);" : ""}
      gl_Position = uView * vec4(position, 1.0);
    }`;
  const fragmentSource = `#version 300 es
    precision highp float;
    in vec2 vEye;
    in vec2 vUv;
    in vec3 vNormal;
    uniform int uLayer;
    uniform vec3 uStroke;
    uniform sampler2D uTexture;
    uniform vec2 uIrisCenter;
    uniform vec2 uGaze;
    uniform float uIrisRadius;
    uniform float uIrisCell;
    uniform bool uWarpPupil;
    uniform vec2 uPupilCenter;
    uniform vec2 uPupilShift;
    uniform vec2 uPupilInvSourceRadii;
    uniform vec2 uPupilInvTargetRadii;
    uniform vec2 uDirection;
    uniform float uOffset;
    uniform float uFeather;
    uniform float uStrength;
    uniform vec3 uTint;
    uniform int uHighlightCount;
    uniform vec3 uHighlights[${maxHighlights}];
    uniform float uHighlightMirror;
    uniform vec2 uHighlightGaze;
    ${withEyeRim ? `
      in vec3 vBindPosition;
      uniform vec3 uRimPoints[${eyeRims.points.length / 3}];
      uniform vec3 uRimLow[2];
      uniform vec3 uRimHigh[2];
      uniform bool uRimMask;
      uniform vec3 uRimSkin;
      ${withCornerRim ? `
      uniform ivec2 uRimUpperEdges;
      uniform vec2 uRimSegments;
      uniform float uRimFade;

      float cornerTint() {
        int eye = vBindPosition.x > 0.0 ? 0 : 1;
        float reach = uRimFade;
        if (all(equal(uRimSegments, vec2(0.0)))
            || any(lessThan(vBindPosition, uRimLow[eye] - reach))
            || any(greaterThan(vBindPosition, uRimHigh[eye] + reach))) return 0.0;
        int start = eye == 0 ? 0 : ${eyeRims.count[0]};
        int count = eye == 0 ? ${eyeRims.count[0]} : ${eyeRims.count[1]};
        float nearest = reach * reach;
        float alongLid = 0.0;
        for (int i = 0; i < count; ++i) {
          vec3 a = uRimPoints[start + i];
          vec3 edge = uRimPoints[start + (i + 1) % count] - a;
          vec3 relative = vBindPosition - a;
          float t = clamp(dot(relative, edge) / dot(edge, edge), 0.0, 1.0);
          vec3 delta = relative - t * edge;
          float squared = dot(delta, delta);
          if (squared >= nearest) continue;
          nearest = squared;
          int upperEdges = uRimUpperEdges[eye];
          bool upper = i < upperEdges;
          float progress = float(upper ? i : i - upperEdges) + t;
          float total = float(upper ? upperEdges : count - upperEdges);
          float fromCorner = min(progress, total - progress);
          float extent = upper ? uRimSegments.x : uRimSegments.y;
          alongLid = extent > 0.0 ? 1.0 - smoothstep(0.0, extent, fromCorner) : 0.0;
        }
        return 0.87 * alongLid * (1.0 - smoothstep(0.00028, reach, sqrt(nearest)));
      }
      ` : `
      uniform mat3 uRimMetric;
      uniform vec3 uRimReach;
      uniform float uRimFade;
      uniform float uRimStrength;
      uniform vec4 uRimAccent;

      vec2 rimDistances() {
        int eye = vBindPosition.x > 0.0 ? 0 : 1;
        vec2 farDistance = vec2(uRimFade, ${rimLineDistanceLimit.toFixed(5)});
        if ((uRimStrength == 0.0 && uRimAccent.a == 0.0)
            || any(lessThan(vBindPosition, uRimLow[eye] - uRimReach))
            || any(greaterThan(vBindPosition, uRimHigh[eye] + uRimReach))) return farDistance;
        int start = eye == 0 ? 0 : ${eyeRims.count[0]};
        int count = eye == 0 ? ${eyeRims.count[0]} : ${eyeRims.count[1]};
        // Native +X is on the viewer's left. Reflect the other eye's
        // distance metric to mirror the Z rotation across the face.
        vec3 mirror = vec3(eye == 0 ? 1.0 : -1.0, 1.0, 1.0);
        vec2 squared = farDistance * farDistance;
        for (int i = 0; i < count; ++i) {
          vec3 a = uRimPoints[start + i];
          vec3 b = uRimPoints[start + (i + 1) % count];
          vec3 edge = b - a;
          vec3 relative = vBindPosition - a;
          if (uRimAccent.a > 0.0) {
            float t = clamp(dot(relative, edge) / dot(edge, edge), 0.0, 1.0);
            vec3 delta = relative - t * edge;
            squared.y = min(squared.y, dot(delta, delta));
          }
          if (uRimStrength > 0.0) {
            vec3 stretchedEdge = uRimMetric * (edge * mirror);
            vec3 stretchedRelative = uRimMetric * (relative * mirror);
            float t = clamp(dot(stretchedRelative, stretchedEdge) / dot(stretchedEdge, stretchedEdge), 0.0, 1.0);
            vec3 delta = stretchedRelative - t * stretchedEdge;
            squared.x = min(squared.x, dot(delta, delta));
          }
        }
        return sqrt(squared);
      }
      `}
    ` : ""}
    out vec4 outputColor;

    vec3 srgb(vec3 linearColor) {
      return mix(
        12.92 * linearColor,
        1.055 * pow(max(linearColor, vec3(0.0)), vec3(1.0 / 2.4)) - 0.055,
        step(vec3(0.0031308), linearColor)
      );
    }

    vec2 samplePupil(vec2 pixel) {
      if (!uWarpPupil) return pixel;
      vec2 offset = pixel - uPupilCenter;
      vec2 support = offset / vec2(${(156 * pupilScale).toFixed(3)}, ${(176 * pupilScale).toFixed(3)});
      float squared = dot(support, support);
      if (squared >= 1.0) return pixel;
      if (squared == 0.0) return uPupilCenter + uPupilShift;
      float radius = sqrt(squared);
      vec2 ray = offset / radius;
      float source = 1.0 / length(ray * uPupilInvSourceRadii);
      float target = 1.0 / length(ray * uPupilInvTargetRadii);
      float slope = source / target;
      if (radius <= target) return uPupilCenter + slope * offset + uPupilShift;
      // Join the pupil and fixed outer iris with their original boundary slopes.
      float span = 1.0 - target;
      float t = (radius - target) / span;
      float delta = 1.0 - source;
      float m0 = slope * span;
      float m1 = span;
      float sampleRadius = source + t * (m0 + t * (3.0 * delta - 2.0 * m0 - m1 + t * (m0 + m1 - 2.0 * delta)));
      float shift = 1.0 - t * t * (3.0 - 2.0 * t);
      return uPupilCenter + ray * sampleRadius + uPupilShift * shift;
    }

    vec3 surfaceHighlights(vec3 base) {
      vec2 point = (vEye - uHighlightGaze) * vec2(uHighlightMirror, 1.0);
      for (int i = 0; i < uHighlightCount; ++i) {
        vec3 highlight = uHighlights[i];
        vec2 local = (point - highlight.xy) / highlight.z;
        float distanceFromCenter = length(local);
        float edge = max(fwidth(distanceFromCenter) * 0.5, 0.015);
        float coverage = 1.0 - smoothstep(1.0 - edge, 1.0 + edge, distanceFromCenter);
        float reflection = 1.0 - smoothstep(0.08, 1.16, length(local + vec2(0.22, 0.29)));
        float core = 1.0 - smoothstep(0.35, 0.92, distanceFromCenter);
        vec3 sheen = mix(vec3(0.82), vec3(1.0), max(reflection, 0.78 * core));
        base = mix(base, sheen, coverage * mix(0.48, 0.99, max(reflection, 0.84 * core)));
      }
      return base;
    }

    void main() {
      if (uLayer == 0) {
        vec3 normal = normalize(vNormal);
        float diffuse = max(dot(normal, normalize(vec3(0.35, 0.62, -0.75))), 0.0);
        ${withEyeRim ? `
          float light = 0.63 + 0.37 * diffuse;
          ${withCornerRim ? `
          float amount = cornerTint();
          vec3 skin = mix(srgb(uRimSkin * light), srgb(vec3(light)), amount);
          outputColor = vec4(uRimMask ? vec3(amount) : skin, 1.0);
          ` : `
          vec2 distance = rimDistances();
          float amount = uRimStrength * (1.0 - smoothstep(0.00035, uRimFade, distance.x));
          // The skin mesh clips the line at the aperture. Use bind-space distance
          // so its width stays independent of the stretched whitening fade.
          float edge = clamp(0.5 * fwidth(distance.y), 0.000055, ${rimLineFeather.toFixed(5)});
          float accent = uRimAccent.a * (1.0 - smoothstep(${rimLineWidth.toFixed(5)} - edge,
            ${rimLineWidth.toFixed(5)} + edge, distance.y));
          vec3 skin = mix(srgb(uRimSkin * light), srgb(vec3(light)), amount);
          if (accent > 0.0) skin = mix(skin, srgb(uRimAccent.rgb * light), accent);
          outputColor = vec4(uRimMask ? vec3(max(amount, accent)) : skin, 1.0);
          `}
        ` : `
          vec3 skin = vec3(0.76, 0.48, 0.40) * (0.63 + 0.37 * diffuse);
          outputColor = vec4(srgb(skin), 1.0);
        `}
      } else if (uLayer == 1) {
        vec2 pixel = uIrisCenter + (vUv - uGaze) * uIrisRadius;
        pixel = clamp(samplePupil(pixel), vec2(0.5), vec2(127.5));
        vec2 atlasUv = (pixel + vec2(uIrisCell * 128.0, 0.0)) / vec2(384.0, 128.0);
        vec3 eye = texture(uTexture, atlasUv).rgb;
        float projection = dot(vEye, uDirection);
        float transition = smoothstep(uOffset - uFeather * 0.5, uOffset + uFeather * 0.5, projection);
        vec3 multiplier = mix(vec3(1.0), uTint, (1.0 - transition) * uStrength);
        outputColor = vec4(srgb(surfaceHighlights(eye * multiplier)), 1.0);
      } else {
        outputColor = vec4(uStroke, 1.0);
      }
    }`;

  function compile(type, source) {
    const shader = gl.createShader(type);
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
      throw new Error(gl.getShaderInfoLog(shader));
    }
    return shader;
  }

  const program = gl.createProgram();
  const vertex = compile(gl.VERTEX_SHADER, vertexSource);
  const fragment = compile(gl.FRAGMENT_SHADER, fragmentSource);
  gl.attachShader(program, vertex);
  gl.attachShader(program, fragment);
  gl.linkProgram(program);
  gl.deleteShader(vertex);
  gl.deleteShader(fragment);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    throw new Error(gl.getProgramInfoLog(program));
  }
  const uniforms = Object.fromEntries([
    "View", "EyeCenter", "Layer", "Stroke", "Texture", "IrisCenter", "Gaze", "IrisRadius", "IrisCell",
    "WarpPupil", "PupilCenter", "PupilShift", "PupilInvSourceRadii", "PupilInvTargetRadii",
    "Direction", "Offset", "Feather", "Strength", "Tint", "HighlightCount", "HighlightMirror",
    "HighlightGaze",
  ].map(name => [name, gl.getUniformLocation(program, "u" + name)]));
  const highlightsLocation = gl.getUniformLocation(program, "uHighlights[0]");
  const highlightData = new Float32Array(maxHighlights * 3);
  const rimUniforms = withEyeRim ? Object.fromEntries([
    "Mask", "Fade", ...(withCornerRim ? ["UpperEdges", "Segments"] : ["Metric", "Reach", "Strength", "Accent"]),
  ].map(name => [name, gl.getUniformLocation(program, "uRim" + name)])) : null;
  const blinkUniforms = withBlink ? {
    amount: gl.getUniformLocation(program, "uBlink"),
    recess: gl.getUniformLocation(program, "uEyeRecess"),
  } : null;

  function mesh({ positions, normals, uv, indices, blinkDelta }) {
    const vao = gl.createVertexArray();
    gl.bindVertexArray(vao);
    for (const [location, components, values] of [[0, 3, positions], [1, 3, normals], [2, 2, uv], [3, 3, blinkDelta]]) {
      if (!values) continue;
      const buffer = gl.createBuffer();
      gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
      gl.bufferData(gl.ARRAY_BUFFER, values, gl.STATIC_DRAW);
      gl.enableVertexAttribArray(location);
      gl.vertexAttribPointer(location, components, gl.FLOAT, false, 0, 0);
    }
    const buffer = gl.createBuffer();
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, indices, gl.STATIC_DRAW);
    return { vao, count: indices.length };
  }

  function texture(pixels, width, height) {
    const value = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, value);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.SRGB8_ALPHA8, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    return value;
  }

  if (eyeRims) {
    gl.useProgram(program);
    gl.uniform3fv(gl.getUniformLocation(program, "uRimPoints[0]"), eyeRims.points);
    gl.uniform3fv(gl.getUniformLocation(program, "uRimLow[0]"), eyeRims.low);
    gl.uniform3fv(gl.getUniformLocation(program, "uRimHigh[0]"), eyeRims.high);
    gl.uniform3fv(gl.getUniformLocation(program, "uRimSkin"), linearTint("#daab93"));
    if (withCornerRim) gl.uniform2i(rimUniforms.UpperEdges, ...eyeRims.upperEdges);
  }
  const face = mesh(faceData);
  const strokes = readStrokes(curves);
  const lashMarks = readLashes(lashes, faceData.blinkDelta);
  const decorations = (withBlink ? [lashMarks, ...strokes] : [...strokes, lashMarks])
    .map(({ color, layer, ...geometry }) => ({ ...mesh(geometry), layer, color: color.map(component => component / 255) }));
  const eyes = readSurfaces(surfaces).map((surface, eye) => {
    const mapping = eyeMapping(anchors[eye], faceData.positions, eye === 0 ? 1 : -1);
    const [x, y] = mapping.center;
    const uv = new Float32Array(surface.positions.length / 3 * 2);
    for (let i = 0; i < uv.length / 2; i += 1) {
      uv.set(mapping.toIris(surface.positions[i * 3] - x, surface.positions[i * 3 + 1] - y), i * 2);
    }
    return { ...mesh({ ...surface, uv }), ...mapping, surface };
  });
  function irisAtlas(source) {
    const { pixels, styles } = prepareAtlas(source);
    return { styles, texture: texture(pixels, atlasWidth, tileSize) };
  }
  const original = irisAtlas(atlas);
  const cleaned = cleanAtlas ? irisAtlas(cleanAtlas) : null;

  function view(state) {
    const yaw = state.yaw * Math.PI / 180;
    const sin = Math.sin(yaw);
    const cos = Math.cos(yaw);
    const aspect = canvas.clientWidth / Math.max(1, canvas.clientHeight);
    const halfWidth = Math.max(.075, .038 * aspect);
    const halfHeight = halfWidth / Math.max(.01, aspect);
    return [
      -cos / halfWidth, 0, sin / .2, 0,
      0, 1 / halfHeight, 0, 0,
      sin / halfWidth, 0, cos / .2, 0,
      -sin * focusZ / halfWidth, -focusY / halfHeight, -cos * focusZ / .2, 1,
    ];
  }

  function project(x, y, z, state) {
    const matrix = view(state);
    const clipX = matrix[0] * x + matrix[8] * z + matrix[12];
    const clipY = matrix[5] * y + matrix[13];
    return [(1 + clipX) / 2, (1 - clipY) / 2];
  }

  function screenPoint(eye, x, y, state) {
    const [cx, cy, cz] = eyes[eye].center;
    return project(cx - x * unit, cy - y * unit, cz, state);
  }

  function highlightMirror(eye, state) {
    return eye === 0 && state.mirrorHighlights !== false ? -1 : 1;
  }

  function gazeOffset(state) {
    return [-state.gazeX * .0058, -state.gazeY * .0045];
  }

  function pupilAmount(state) {
    const amount = state.pupilExpansion;
    return Number.isFinite(amount) ? Math.min(1, Math.max(0, amount)) : 0;
  }

  function highlightRadius(radius, state) {
    const minimumScale = .8;
    const maximumScale = 1.375;
    return radius * (minimumScale + (maximumScale - minimumScale) * pupilAmount(state));
  }

  function pupilShape(profile, amount) {
    if (!profile) return null;
    const [sourceX, sourceY, sourceRx, sourceRy] = profile.source;
    const [centerX, centerY] = profile.center;
    const progress = 2 * amount;
    const index = Math.min(Math.floor(progress), 1);
    const blend = progress - index;
    const [fromX, fromY] = profile.seeds[index];
    const [toX, toY] = profile.seeds[index + 1];
    const targetRx = fromX + (toX - fromX) * blend;
    const targetRy = fromY + (toY - fromY) * blend;
    return {
      center: [centerX * pupilScale + irisMargin, centerY * pupilScale + irisMargin],
      shift: [(sourceX - centerX) * pupilScale, (sourceY - centerY) * pupilScale],
      sourceRadii: [sourceRx * pupilScale, sourceRy * pupilScale],
      targetRadii: [targetRx * pupilScale, targetRy * pupilScale],
      warp: sourceX !== centerX || sourceY !== centerY || sourceRx !== targetRx || sourceRy !== targetRy,
    };
  }

  function applyPupilShape(pupil) {
    gl.uniform1i(uniforms.WarpPupil, pupil?.warp ? 1 : 0);
    if (!pupil?.warp) return;
    gl.uniform2fv(uniforms.PupilCenter, pupil.center);
    gl.uniform2fv(uniforms.PupilShift, pupil.shift);
    gl.uniform2fv(uniforms.PupilInvSourceRadii, pupil.sourceRadii.map(radius => 1 / radius));
    gl.uniform2fv(uniforms.PupilInvTargetRadii, pupil.targetRadii.map(radius => 1 / radius));
  }

  function irisLayout(state) {
    const style = Number(state.style);
    const atlas = state.useCleanAtlas === true && cleaned ? cleaned : original;
    const shapes = state.pupilShapes ?? assets.pupilShapes;
    return { ...atlas.styles[style], texture: atlas.texture, pupil: pupilShape(shapes?.[style], pupilAmount(state)) };
  }

  function highlightCenters(eyeIndex, highlights, state, iris, gaze) {
    if (!iris.pupil || !highlights.length) return highlights.map(({ x, y }) => [x, y]);
    const eye = eyes[eyeIndex];
    const mirror = highlightMirror(eyeIndex, state);
    const [radiusX, radiusY] = iris.pupil.targetRadii;
    const toEllipse = (x, y) => {
      const [u, v] = eye.toIris(-x * unit * mirror, -y * unit);
      return [u * iris.halfHeight / radiusX, v * iris.halfHeight / radiusY];
    };
    const fromEllipse = (x, y) => {
      const [u, v] = eye.fromIris(x * radiusX / iris.halfHeight, y * radiusY / iris.halfHeight);
      return [-mirror * u / unit, -v / unit];
    };
    const center = iris.pupil.center.map((value, axis) => (value - iris.center[axis]) / iris.halfHeight);
    const [centerX, centerY] = eye.fromIris(...center);
    const localX = -gaze[0] * mirror / unit;
    const localY = -gaze[1] / unit;
    const limit = value => Math.max(-1, Math.min(1, value));
    const angle = 5 * Math.PI / 180 * limit(localX / .42);
    const sin = Math.sin(angle);
    const cos = Math.cos(angle);
    const rim = .82;
    const normalized = highlights.map(({ x, y }) => toEllipse(x, y));
    const yFit = Math.min(1, .73 / Math.max(...normalized.map(([, y]) => Math.abs(y))));
    const xFit = normalized.reduce((fit, [x, y]) => {
      const room = Math.sqrt(Math.max(0, rim ** 2 - (y * yFit) ** 2));
      return Math.min(fit, x ? room / Math.abs(x) : 1);
    }, 1);
    // Rotate in eye-plane units to keep the angle independent of pupil aspect.
    const rotated = normalized.map(([nx, ny]) => {
      const [x, y] = fromEllipse(nx * xFit, ny * yFit);
      return toEllipse(cos * x - sin * y, sin * x + cos * y);
    });
    const fit = Math.min(1, rim / Math.max(...rotated.map(([x, y]) => Math.hypot(x, y))));
    const slide = -.16 * limit(localY / .32);
    return rotated.map(([nx, ny]) => {
      const [x, y] = fromEllipse(nx * fit, ny * fit + slide);
      return [x - mirror * centerX / unit, y - centerY / unit];
    });
  }

  function highlightPoint(eye, x, y, state, index = -1, guideOffset = 0) {
    const { center: [cx, cy, cz], surface: { positions, indices } } = eyes[eye];
    const gaze = gazeOffset(state);
    const spots = state.highlights ?? [];
    if (index < 0) index = spots.findIndex(spot => spot.x === x && spot.y === y);
    const group = index < 0 ? [{ x, y }] : spots.map((spot, at) => at === index ? { x, y } : spot);
    const [localX, localY] = highlightCenters(eye, group, state, irisLayout(state), gaze)[Math.max(index, 0)];
    const px = cx + gaze[0] - localX * unit * highlightMirror(eye, state);
    const py = cy + gaze[1] - (localY + guideOffset) * unit;
    for (let i = 0; i < indices.length; i += 3) {
      const a = indices[i] * 3;
      const b = indices[i + 1] * 3;
      const c = indices[i + 2] * 3;
      const ax = positions[a];
      const ay = positions[a + 1];
      const bx = positions[b] - ax;
      const by = positions[b + 1] - ay;
      const cx = positions[c] - ax;
      const cy = positions[c + 1] - ay;
      const dx = px - ax;
      const dy = py - ay;
      const determinant = bx * cy - by * cx;
      const u = (dx * cy - dy * cx) / determinant;
      const v = (bx * dy - by * dx) / determinant;
      if (u >= 0 && v >= 0 && u + v <= 1) {
        const depth = positions[a + 2] * (1 - u - v) + positions[b + 2] * u + positions[c + 2] * v;
        return project(px, py, depth, state);
      }
    }
    return project(px, py, cz, state);
  }

  function gradientDirection(eye, angle) {
    // EyeR is on the viewer's left. Mirror the tilt across the face for EyeL.
    const radians = (eye === 0 ? angle : -angle) * Math.PI / 180;
    return [Math.sin(radians), Math.cos(radians)];
  }

  function linearTint(hex) {
    const rgb = Number.parseInt(hex.slice(1), 16);
    return [16, 8, 0].map(shift => {
      const s = ((rgb >> shift) & 255) / 255;
      return s <= .04045 ? s / 12.92 : ((s + .055) / 1.055) ** 2.4;
    });
  }

  function renderMesh(part) {
    gl.bindVertexArray(part.vao);
    gl.drawElements(gl.TRIANGLES, part.count, gl.UNSIGNED_INT, 0);
  }

  function draw(state) {
    const pixelRatio = window.devicePixelRatio || 1;
    const width = Math.max(1, Math.round(canvas.clientWidth * pixelRatio));
    const height = Math.max(1, Math.round(canvas.clientHeight * pixelRatio));
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
    gl.viewport(0, 0, width, height);
    gl.clearColor(.074, .059, .091, 1);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    gl.enable(gl.DEPTH_TEST);
    gl.useProgram(program);
    gl.uniformMatrix4fv(uniforms.View, false, view(state));
    const closure = withBlink ? state.blink ?? 0 : 0;
    const visible = layer => !withBlink || state.layers?.[layer] !== false;
    if (blinkUniforms) {
      gl.uniform1f(blinkUniforms.amount, closure);
      gl.uniform1f(blinkUniforms.recess, 0);
    }
    gl.uniform1i(uniforms.Layer, 0);
    if (rimUniforms) gl.uniform1i(rimUniforms.Mask, state.rimMask ? 1 : 0);
    if (withCornerRim) {
      gl.uniform2f(rimUniforms.Segments, ...state.rimSegments);
      gl.uniform1f(rimUniforms.Fade, state.rimFade);
    } else if (rimUniforms) {
      const rim = state.rim;
      const { xScale, yScale, zScale, rotationZ } = rim;
      const angle = rotationZ * Math.PI / 180;
      const cos = Math.cos(angle);
      const sin = Math.sin(angle);
      const fade = rim.fadeMm / 1000;
      // Compose native-to-Blender axes (x, -z, y), inverse Z rotation,
      // and the inverse stretches. WebGL matrices are column-major.
      gl.uniformMatrix3fv(rimUniforms.Metric, false, [
        cos / xScale, -sin / yScale, 0,
        0, 0, 1 / zScale,
        -sin / xScale, -cos / yScale, 0,
      ]);
      // The rotated fade ellipsoid's extents in native X, Y, Z.
      const lineReach = rim.accent ? rimLineDistanceLimit : 0;
      gl.uniform3f(rimUniforms.Reach,
        Math.max(lineReach, fade * Math.hypot(cos * xScale, sin * yScale)),
        Math.max(lineReach, fade * zScale),
        Math.max(lineReach, fade * Math.hypot(sin * xScale, cos * yScale)));
      gl.uniform1f(rimUniforms.Fade, fade);
      gl.uniform1f(rimUniforms.Strength, rim.strength);
      if (rim.accent) {
        gl.uniform4f(rimUniforms.Accent, ...linearTint(rim.accent.color), rim.accent.strength);
      } else {
        gl.uniform4f(rimUniforms.Accent, 0, 0, 0, 0);
      }
    }
    if (visible("face")) renderMesh(face);
    if (rimUniforms && state.rimMask) return;

    const style = Number(state.style);
    const iris = irisLayout(state);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, iris.texture);
    gl.uniform1i(uniforms.Texture, 0);
    gl.uniform1i(uniforms.Layer, 1);
    gl.uniform2fv(uniforms.IrisCenter, iris.center);
    gl.uniform1f(uniforms.IrisRadius, iris.halfHeight);
    gl.uniform1f(uniforms.IrisCell, style);
    applyPupilShape(iris.pupil);
    gl.uniform1f(uniforms.Offset, state.offset);
    gl.uniform1f(uniforms.Feather, Math.max(.001, state.feather));
    gl.uniform1f(uniforms.Strength, state.enabled ? state.strength : 0);
    gl.uniform3fv(uniforms.Tint, linearTint(state.tint));
    const highlights = (state.highlights ?? []).filter(({ x, y, radius }) =>
      [x, y, radius].every(Number.isFinite) && radius > 0).slice(0, maxHighlights);
    const highlightCount = highlights.length;
    gl.uniform1i(uniforms.HighlightCount, highlightCount);
    const gaze = gazeOffset(state);
    const [gazeX, gazeY] = gaze;
    gl.uniform2f(uniforms.HighlightGaze, -gazeX / unit, -gazeY / unit);
    if (blinkUniforms) {
      const t = 51 / 70;
      const shape = closure * t * t * (3 - 2 * t);
      gl.uniform1f(blinkUniforms.recess, .0014 * 4 * shape * (1 - shape));
    }
    const drawnEyes = (closure < .98 || assets.inspectClosedEyes) && visible("eyes") ? eyes : [];
    for (const [index, eye] of drawnEyes.entries()) {
      gl.uniform2f(uniforms.EyeCenter, eye.center[0], eye.center[1]);
      gl.uniform2fv(uniforms.Direction, gradientDirection(index, state.angle));
      gl.uniform2fv(uniforms.Gaze, eye.toIris(gazeX, gazeY));
      gl.uniform1f(uniforms.HighlightMirror, highlightMirror(index, state));
      if (highlightCount) {
        const centers = highlightCenters(index, highlights, state, iris, gaze);
        for (const [i, [x, y]] of centers.entries()) {
          highlightData.set([x, y, highlightRadius(highlights[i].radius, state)], i * 3);
        }
        gl.uniform3fv(highlightsLocation, highlightData);
      }
      renderMesh(eye);
    }

    if (blinkUniforms) gl.uniform1f(blinkUniforms.recess, 0);
    gl.uniform1i(uniforms.Layer, 2);
    for (const decoration of decorations) {
      if (!visible(decoration.layer)) continue;
      if (blinkUniforms && browBlink) {
        const gain = decoration.layer === "brows" ? state.browFollow ?? 0 :
          decoration.layer === "outline" ? state.smallBrowFollow ?? .75 : 1;
        gl.uniform1f(blinkUniforms.amount, closure * gain);
      }
      gl.uniform3fv(uniforms.Stroke, decoration.color);
      renderMesh(decoration);
    }
  }

  const rimSegmentLimits = withCornerRim ? [
    Math.floor(Math.min(...eyeRims.upperEdges) / 2),
    Math.floor(Math.min(...eyeRims.count.map((count, eye) => count - eyeRims.upperEdges[eye])) / 2),
  ] : null;
  return { draw, screenPoint, highlightPoint, highlightRadius, gradientDirection, rimSegmentLimits };
}
