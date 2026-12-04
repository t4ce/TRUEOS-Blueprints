(() => {
    'use strict';

    const weights = [1, Math.SQRT1_2, 1];
    const profile = [
        { points: [[0, -1], [1, -1], [1, 0]], weights },
        { points: [[1, 0], [1, 1], [0, 1]], weights },
    ];

    function evaluate(segment, t) {
        const { points, weights } = typeof segment === 'number' ? profile[segment] : segment;
        const s = 1 - t;
        const b = [s * s * weights[0], 2 * s * t * weights[1], t * t * weights[2]];
        const denominator = b[0] + b[1] + b[2];
        return [0, 1].map(axis => (
            points[0][axis] * b[0] + points[1][axis] * b[1] + points[2][axis] * b[2]
        ) / denominator);
    }

    // The control polygons are circular quadrants of a revolved meridian.
    // Evaluate that same sphere implicitly, with no sampled surface grid.
    const bottom = evaluate(0, 0)[1];
    const top = evaluate(1, 1)[1];
    const centerY = (top + bottom) / 2;
    const [midRadial, midY] = evaluate(1, 0.5);
    const radius = Math.hypot(midRadial, midY - centerY);
    const equator = evaluate(0, 1)[1] - centerY;
    const cameraDistance = 3.2 * radius;
    const authoredRed = [211, 64, 89];
    const background = [17, 20, 25];
    const radians = Math.PI / 180;

    function linear(byte) {
        const s = byte / 255;
        return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
    }

    function toByte(value) {
        const c = Math.max(0, Math.min(1, value));
        return (c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055) * 255;
    }

    const red = authoredRed.map(linear);
    const clear = background.map(linear);
    const backgroundCss = `rgb(${background.join(',')})`;
    const normalized = xyz => xyz.map(component => component / Math.hypot(...xyz));
    const key = normalized([-0.50, 0.71, 0.60]);
    const fill = normalized([0.60, -0.29, 0.74]);

    function camera({ yaw = 0, pitch = 0, zoom = 1, perspective = true } = {}, width, height) {
        const sinYaw = Math.sin(yaw * radians);
        const cosYaw = Math.cos(yaw * radians);
        const sinPitch = Math.sin(pitch * radians);
        const cosPitch = Math.cos(pitch * radians);
        const inView = ([x, y, z]) => {
            const horizontal = sinYaw * x + cosYaw * z;
            return [
                cosYaw * x - sinYaw * z,
                cosPitch * y - sinPitch * horizontal,
                sinPitch * y + cosPitch * horizontal,
            ];
        };
        return {
            axis: [0, cosPitch, sinPitch],
            key: inView(key),
            fill: inView(fill),
            pixelScale: (2 * radius) / (0.77 * zoom * Math.min(width, height)),
            perspective,
        };
    }

    function pixelSize(canvas) {
        const bounds = canvas.getBoundingClientRect();
        const ratio = window.devicePixelRatio || 1;
        const width = Math.max(1, Math.round(bounds.width * ratio));
        const height = Math.max(1, Math.round(bounds.height * ratio));
        if (canvas.width !== width) canvas.width = width;
        if (canvas.height !== height) canvas.height = height;
        return [width, height];
    }

    const vertexSource = `#version 300 es
        void main() {
            vec2 corner = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
            gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
        }
    `;

    const fragmentSource = `#version 300 es
        precision highp float;
        uniform vec2 uSize;
        uniform float uPixelScale;
        uniform float uRadius;
        uniform float uDistance;
        uniform float uEquator;
        uniform bool uPerspective;
        uniform vec3 uAxis;
        uniform vec3 uKey;
        uniform vec3 uFill;
        uniform vec3 uRed;
        uniform vec3 uBackground;
        out vec4 color;

        vec3 srgb(vec3 linearColor) {
            vec3 c = clamp(linearColor, 0.0, 1.0);
            return mix(12.92 * c, 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055,
                       step(vec3(0.0031308), c));
        }

        void main() {
            vec2 p = (gl_FragCoord.xy - 0.5 * uSize) * uPixelScale;
            vec3 origin = vec3(uPerspective ? vec2(0.0) : p, uDistance);
            vec3 ray = uPerspective ? normalize(vec3(p, -uDistance)) : vec3(0.0, 0.0, -1.0);
            float b = dot(origin, ray);
            float discriminant = b * b - dot(origin, origin) + uRadius * uRadius;
            float edgeWidth = max(0.5 * fwidth(discriminant), 0.000001);
            float coverage = smoothstep(-edgeWidth, edgeWidth, discriminant);

            vec3 hit = origin + (-b - sqrt(max(discriminant, 0.0))) * ray;
            float height = dot(hit, uAxis) - uEquator;
            float seamWidth = max(0.5 * fwidth(height), 0.000001);
            float redCoverage = smoothstep(-seamWidth, seamWidth, height);
            if (coverage == 0.0) {
                color = vec4(srgb(uBackground), 1.0);
                return;
            }

            vec3 normal = normalize(hit);
            vec3 base = mix(vec3(1.0), uRed, redCoverage);
            float diffuse = 0.29 + 0.60 * max(dot(normal, uKey), 0.0)
                                 + 0.10 * max(dot(normal, uFill), 0.0);
            float highlight = max(dot(normal, normalize(uKey - ray)), 0.0);
            float reflection = 0.16 * pow(highlight, 46.0) + 0.05 * pow(highlight, 10.0);
            float rim = 0.025 * pow(1.0 - clamp(dot(normal, -ray), 0.0, 1.0), 3.0);
            vec3 shaded = diffuse * base + vec3(reflection) + vec3(0.55, 0.73, 1.0) * rim;
            color = vec4(srgb(mix(uBackground, shaded, coverage)), 1.0);
        }
    `;

    function shader(gl, type, source) {
        const shader = gl.createShader(type);
        gl.shaderSource(shader, source);
        gl.compileShader(shader);
        if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
            throw new Error(gl.getShaderInfoLog(shader));
        }
        return shader;
    }

    function createWebGl(canvas, gl) {
        const vertex = shader(gl, gl.VERTEX_SHADER, vertexSource);
        const fragment = shader(gl, gl.FRAGMENT_SHADER, fragmentSource);
        const program = gl.createProgram();
        gl.attachShader(program, vertex);
        gl.attachShader(program, fragment);
        gl.linkProgram(program);
        if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
            throw new Error(gl.getProgramInfoLog(program));
        }
        gl.deleteShader(vertex);
        gl.deleteShader(fragment);
        const uniforms = Object.fromEntries([
            'Size', 'PixelScale', 'Radius', 'Distance', 'Equator', 'Perspective',
            'Axis', 'Key', 'Fill', 'Red', 'Background',
        ].map(name => [name, gl.getUniformLocation(program, `u${name}`)]));
        const array = gl.createVertexArray();

        return {
            draw(options) {
                const [width, height] = pixelSize(canvas);
                const view = camera(options, width, height);
                gl.viewport(0, 0, width, height);
                gl.useProgram(program);
                gl.bindVertexArray(array);
                gl.uniform2f(uniforms.Size, width, height);
                gl.uniform1f(uniforms.PixelScale, view.pixelScale);
                gl.uniform1f(uniforms.Radius, radius);
                gl.uniform1f(uniforms.Distance, cameraDistance);
                gl.uniform1f(uniforms.Equator, equator);
                gl.uniform1i(uniforms.Perspective, Number(view.perspective));
                gl.uniform3fv(uniforms.Axis, view.axis);
                gl.uniform3fv(uniforms.Key, view.key);
                gl.uniform3fv(uniforms.Fill, view.fill);
                gl.uniform3fv(uniforms.Red, red);
                gl.uniform3fv(uniforms.Background, clear);
                gl.drawArrays(gl.TRIANGLES, 0, 3);
            },
        };
    }

    function createCanvas(canvas, context) {
        return {
            draw(options) {
                const [width, height] = pixelSize(canvas);
                const { pixelScale, perspective, axis, key, fill } = camera(options, width, height);
                const drawRadius = radius / pixelScale;
                const bound = (perspective
                    ? drawRadius / Math.sqrt(1 - (radius / cameraDistance) ** 2)
                    : drawRadius) + 1;
                const xStart = Math.max(0, Math.floor(width / 2 - bound));
                const yStart = Math.max(0, Math.floor(height / 2 - bound));
                const cropWidth = Math.min(width, Math.ceil(width / 2 + bound)) - xStart;
                const cropHeight = Math.min(height, Math.ceil(height / 2 + bound)) - yStart;
                const image = context.createImageData(cropWidth, cropHeight);
                const { data } = image;
                const distanceSquared = cameraDistance * cameraDistance;
                const radiusSquared = radius * radius;
                const projectedRadius = bound - 1;
                const [keyX, keyY, keyZ] = key;
                const [fillX, fillY, fillZ] = fill;

                let i = 0;
                for (let row = yStart; row < yStart + cropHeight; row++) {
                    const screenY = height / 2 - row - 0.5;
                    const y = screenY * pixelScale;
                    for (let col = xStart; col < xStart + cropWidth; col++, i += 4) {
                        const screenX = col + 0.5 - width / 2;
                        const coverage = Math.min(1, projectedRadius + 0.5 - Math.hypot(screenX, screenY));
                        data[i + 3] = 255;
                        if (coverage <= 0) {
                            data[i] = background[0];
                            data[i + 1] = background[1];
                            data[i + 2] = background[2];
                            continue;
                        }
                        const x = screenX * pixelScale;
                        const inverseLength = perspective ? 1 / Math.sqrt(x * x + y * y + distanceSquared) : 0;
                        const dx = x * inverseLength;
                        const dy = y * inverseLength;
                        const dz = perspective ? -cameraDistance * inverseLength : -1;
                        const b = cameraDistance * dz;
                        const discriminant = b * b - distanceSquared + radiusSquared
                            - (perspective ? 0 : x * x + y * y);
                        const t = -b - Math.sqrt(Math.max(0, discriminant));
                        const hitX = perspective ? t * dx : x;
                        const hitY = perspective ? t * dy : y;
                        const hitZ = cameraDistance + t * dz;
                        const hitHeight = hitY * axis[1] + hitZ * axis[2] - equator;
                        const seam = pixelScale * (0.5 + 0.375 * Math.abs(axis[2]) / Math.max(0.14, hitZ / radius));
                        const u = Math.max(0, Math.min(1, hitHeight / (2 * seam) + 0.5));
                        const redCoverage = u * u * (3 - 2 * u);
                        const inverseRadius = 1 / Math.hypot(hitX, hitY, hitZ);
                        const nx = hitX * inverseRadius;
                        const ny = hitY * inverseRadius;
                        const nz = hitZ * inverseRadius;
                        const diffuse = 0.29 + 0.60 * Math.max(0, nx * keyX + ny * keyY + nz * keyZ)
                            + 0.10 * Math.max(0, nx * fillX + ny * fillY + nz * fillZ);
                        const highlight = Math.max(0, (nx * (keyX - dx) + ny * (keyY - dy) + nz * (keyZ - dz))
                            / Math.hypot(keyX - dx, keyY - dy, keyZ - dz));
                        const reflection = 0.16 * highlight ** 46 + 0.05 * highlight ** 10;
                        const rim = 0.025 * (1 - Math.max(0, -(nx * dx + ny * dy + nz * dz))) ** 3;
                        const channel = (k, rimTint) => {
                            const base = 1 + (red[k] - 1) * redCoverage;
                            return toByte(clear[k] + coverage * (diffuse * base + reflection + rimTint * rim - clear[k]));
                        };
                        data[i] = channel(0, 0.55);
                        data[i + 1] = channel(1, 0.73);
                        data[i + 2] = channel(2, 1);
                    }
                }

                context.fillStyle = backgroundCss;
                context.fillRect(0, 0, width, height);
                context.putImageData(image, xStart, yStart);
            },
        };
    }

    function create(canvas) {
        const gl = canvas.getContext('webgl2', { alpha: false, antialias: false, depth: false });
        if (gl) return createWebGl(canvas, gl);
        const context = canvas.getContext('2d', { alpha: false });
        if (!context) throw new Error('The sphere needs a WebGL 2 or Canvas 2D context.');
        return createCanvas(canvas, context);
    }

    window.VectorSphere = { profile, evaluate, create };
})();
