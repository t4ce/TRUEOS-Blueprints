"use strict";

async function createEyeCastRenderer(canvas, assets) {
  const tileSize = 128;
  const irisSize = 96;
  const cellSize = 512;
  const atlasWidth = 3 * tileSize;
  const unit = .014;
  const focusY = 1.372;
  const focusZ = -.055;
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

  const [model, surfaces, atlas, details, cutout] = await Promise.all([
    bytes(assets.model), bytes(assets.surfaces), image(assets.atlas),
    image(assets.details), bytes(assets.cutout),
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

  function readCutout(buffer, face) {
    const data = new DataView(buffer);
    const vertexCount = data.getUint32(0, true);
    const indexCount = data.getUint32(4, true);
    const indexOffset = 8 + vertexCount * 28;
    if (indexOffset + indexCount * 4 !== data.byteLength) throw new Error("Invalid eyelash cutout.");
    const positions = new Float32Array(vertexCount * 3);
    const uv = new Float32Array(vertexCount * 2);
    for (let i = 0; i < vertexCount; i += 1) {
      const record = 8 + i * 28;
      const a = data.getUint32(record, true) * 3;
      const b = data.getUint32(record + 4, true) * 3;
      const c = data.getUint32(record + 8, true) * 3;
      const u = data.getFloat32(record + 12, true);
      const v = data.getFloat32(record + 16, true);
      for (let axis = 0; axis < 3; axis += 1) {
        positions[i * 3 + axis] = face[a + axis] * u + face[b + axis] * v + face[c + axis] * (1 - u - v);
      }
      uv[i * 2] = data.getFloat32(record + 20, true);
      uv[i * 2 + 1] = data.getFloat32(record + 24, true);
    }
    const indices = Uint32Array.from({ length: indexCount }, (_, i) => data.getUint32(indexOffset + i * 4, true));
    return { positions, uv, indices };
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
    };
  }

  function prepareAtlas(source) {
    if (source.naturalWidth !== 3 * cellSize || source.naturalHeight !== cellSize) {
      throw new Error("Expected three 512 pixel Lily iris cells.");
    }
    const scratch = document.createElement("canvas");
    scratch.width = source.naturalWidth;
    scratch.height = source.naturalHeight;
    const context = scratch.getContext("2d", { willReadFrequently: true });
    context.drawImage(source, 0, 0);
    const input = context.getImageData(0, 0, scratch.width, scratch.height).data;
    const output = new Uint8Array(atlasWidth * tileSize * 4).fill(255);
    const margin = (tileSize - irisSize) / 2;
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
          const white = (opaque - alpha) * 255;
          const pixel = ((y + margin) * atlasWidth + style * tileSize + x + margin) * 4;
          for (let channel = 0; channel < 3; channel += 1) {
            output[pixel + channel] = Math.round((color[channel] + white) / opaque);
          }
          if (alpha >= samples * 160) {
            for (const [axis, value] of [x, y].entries()) {
              low[axis] = Math.min(low[axis], value + margin + .5);
              high[axis] = Math.max(high[axis], value + margin + .5);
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

  const vertexSource = `#version 300 es
    layout(location = 0) in vec3 aPosition;
    layout(location = 1) in vec3 aNormal;
    layout(location = 2) in vec2 aUv;
    uniform mat4 uView;
    uniform vec2 uEyeCenter;
    out vec2 vEye;
    out vec2 vUv;
    out vec3 vNormal;
    void main() {
      vEye = (uEyeCenter - aPosition.xy) / ${unit.toFixed(3)};
      vUv = aUv;
      vNormal = aNormal;
      gl_Position = uView * vec4(aPosition, 1.0);
    }`;
  const fragmentSource = `#version 300 es
    precision highp float;
    in vec2 vEye;
    in vec2 vUv;
    in vec3 vNormal;
    uniform int uLayer;
    uniform sampler2D uTexture;
    uniform vec2 uIrisCenter;
    uniform vec2 uGaze;
    uniform float uIrisRadius;
    uniform float uIrisCell;
    uniform vec2 uDirection;
    uniform float uOffset;
    uniform float uFeather;
    uniform float uStrength;
    uniform vec3 uTint;
    out vec4 outputColor;

    vec3 srgb(vec3 linearColor) {
      return mix(
        12.92 * linearColor,
        1.055 * pow(max(linearColor, vec3(0.0)), vec3(1.0 / 2.4)) - 0.055,
        step(vec3(0.0031308), linearColor)
      );
    }
    void main() {
      if (uLayer == 0) {
        vec3 normal = normalize(vNormal);
        float diffuse = max(dot(normal, normalize(vec3(0.35, 0.62, -0.75))), 0.0);
        vec3 skin = vec3(0.76, 0.48, 0.40) * (0.63 + 0.37 * diffuse);
        outputColor = vec4(srgb(skin), 1.0);
      } else if (uLayer == 1) {
        vec2 pixel = clamp(uIrisCenter + (vUv - uGaze) * uIrisRadius, vec2(0.5), vec2(127.5));
        vec2 atlasUv = (pixel + vec2(uIrisCell * 128.0, 0.0)) / vec2(384.0, 128.0);
        vec3 eye = texture(uTexture, atlasUv).rgb;
        float projection = dot(vEye, uDirection);
        float transition = smoothstep(uOffset - uFeather * 0.5, uOffset + uFeather * 0.5, projection);
        vec3 multiplier = mix(vec3(1.0), uTint, (1.0 - transition) * uStrength);
        outputColor = vec4(srgb(eye * multiplier), 1.0);
      } else {
        vec4 detail = texture(uTexture, vUv);
        if (detail.a < 0.02) discard;
        outputColor = vec4(srgb(detail.rgb), detail.a);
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
    "View", "EyeCenter", "Layer", "Texture", "IrisCenter", "Gaze", "IrisRadius", "IrisCell",
    "Direction", "Offset", "Feather", "Strength", "Tint",
  ].map(name => [name, gl.getUniformLocation(program, "u" + name)]));

  function mesh({ positions, normals, uv, indices }) {
    const vao = gl.createVertexArray();
    gl.bindVertexArray(vao);
    for (const [location, components, values] of [[0, 3, positions], [1, 3, normals], [2, 2, uv]]) {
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
    if (pixels instanceof Uint8Array) {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.SRGB8_ALPHA8, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
    } else {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.SRGB8_ALPHA8, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
    }
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    return value;
  }

  const faceData = readFace(model);
  const face = mesh(faceData);
  const decoration = mesh(readCutout(cutout, faceData.positions));
  const eyes = readSurfaces(surfaces).map((surface, eye) => {
    const mapping = eyeMapping(anchors[eye], faceData.positions, eye === 0 ? 1 : -1);
    const [x, y] = mapping.center;
    const uv = new Float32Array(surface.positions.length / 3 * 2);
    for (let i = 0; i < uv.length / 2; i += 1) {
      uv.set(mapping.toIris(surface.positions[i * 3] - x, surface.positions[i * 3 + 1] - y), i * 2);
    }
    return { ...mesh({ ...surface, uv }), ...mapping };
  });
  const iris = prepareAtlas(atlas);
  const irisTexture = texture(iris.pixels, atlasWidth, tileSize);
  const detailTexture = texture(details);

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

  function screenPoint(eye, x, y, state) {
    const [cx, cy, cz] = eyes[eye].center;
    const matrix = view(state);
    const clipX = matrix[0] * (cx - x * unit) + matrix[8] * cz + matrix[12];
    const clipY = matrix[5] * (cy - y * unit) + matrix[13];
    return [(1 + clipX) / 2, (1 - clipY) / 2];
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
    gl.uniform1i(uniforms.Layer, 0);
    renderMesh(face);

    const style = Number(state.style);
    const { center, halfHeight } = iris.styles[style];
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, irisTexture);
    gl.uniform1i(uniforms.Texture, 0);
    gl.uniform1i(uniforms.Layer, 1);
    gl.uniform2fv(uniforms.IrisCenter, center);
    gl.uniform1f(uniforms.IrisRadius, halfHeight);
    gl.uniform1f(uniforms.IrisCell, style);
    gl.uniform1f(uniforms.Offset, state.offset);
    gl.uniform1f(uniforms.Feather, Math.max(.001, state.feather));
    gl.uniform1f(uniforms.Strength, state.enabled ? state.strength : 0);
    gl.uniform3fv(uniforms.Tint, linearTint(state.tint));
    for (const [index, eye] of eyes.entries()) {
      gl.uniform2f(uniforms.EyeCenter, eye.center[0], eye.center[1]);
      gl.uniform2fv(uniforms.Direction, gradientDirection(index, state.angle));
      gl.uniform2fv(uniforms.Gaze, eye.toIris(-state.gazeX * .0058, -state.gazeY * .0045));
      renderMesh(eye);
    }

    gl.bindTexture(gl.TEXTURE_2D, detailTexture);
    gl.uniform1i(uniforms.Layer, 2);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    gl.enable(gl.POLYGON_OFFSET_FILL);
    gl.polygonOffset(-1, -1);
    gl.depthMask(false);
    renderMesh(decoration);
    gl.depthMask(true);
    gl.disable(gl.POLYGON_OFFSET_FILL);
    gl.disable(gl.BLEND);
  }

  return { draw, screenPoint, gradientDirection };
}
