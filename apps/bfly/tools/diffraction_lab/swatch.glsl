// Standalone rounded foil swatch with an analytic surface frame.
vec3 diffractionPixel(vec2 pixel, vec2 resolution, float yaw, float pitch,
                      float strength, int orders)
{
    float scale = min(resolution.y, resolution.x / 1.6);
    vec2 screen = (pixel - resolution * 0.5) / scale;
    vec2 p = vec2(0.985 * screen.x - 0.174 * screen.y,
                  -0.174 * screen.x - 0.985 * screen.y);
    vec2 halfSize = vec2(0.665, 0.324);
    float radius = 0.068;
    vec2 corner = DIFFRACTION_ABS(p) - halfSize + radius;
    float edge = length(max(corner, vec2(0.0, 0.0))) + min(max(corner.x, corner.y), 0.0) - radius;

    float lightPool = max(0.0, 1.0 - dot(screen, screen) * 1.25);
    vec3 background = vec3(0.010, 0.013, 0.019) + lightPool * vec3(0.013, 0.016, 0.022);
    float shadow = 1.0 - smoothstep(-0.018, 0.050, edge - 0.020);
    background *= 1.0 - 0.62 * shadow;
    float antialias = 0.75 / scale;
    if (edge >= antialias) {
        return background;
    }

    // Dome the swatch and add a shallow crease across the foil.
    float crease = p.y - 0.14 * p.x;
    float creaseSlope = 0.105 * sin(crease * 9.0);
    float dx = -0.63 * p.x - 0.14 * creaseSlope;
    float dy = -1.05 * p.y + creaseSlope;
    vec3 surface = vec3(p.x, p.y, 0.09 - 0.315 * p.x * p.x - 0.525 * p.y * p.y);
    vec3 N = normalize(vec3(-dx, -dy, 1.0));
    vec3 along = normalize(vec3(1.0, 0.0, dx));
    vec3 across = cross(N, along);

    // Reduced amplitude and frequency for the screen-sized swatch.
    float rib = sin(320.0 * p.x + 1.3 * sin(15.0 * p.y));
    vec3 bumpNormal = normalize(N + along * (0.025 * rib) + across * (0.018 * rib));
    vec3 T = mix(along, bumpNormal, 0.04685194);
    vec3 eye = vec3(1.65 * sin(yaw) * cos(pitch), 1.65 * sin(pitch),
                    1.65 * cos(yaw) * cos(pitch));
    vec3 V = normalize(eye - surface);
    vec3 L = normalize(vec3(-0.94, 0.69, 2.55) - surface);

    float grazing = 1.0 - max(dot(N, V), 0.0);
    float highlight = max(dot(N, normalize(V + L)), 0.0);
    float highlightSquared = highlight * highlight;
    float highlight8 = highlightSquared * highlightSquared;
    highlight8 *= highlight8;
    float sheen = highlight8 * (0.038 + 0.18 * highlight8 * highlight8);
    float rim = smoothstep(-0.033, 0.0, edge);
    float brushed = 0.98 + 0.02 * rib;
    vec3 metal = (vec3(0.017, 0.020, 0.027) + sheen + 0.03 * grazing) * brushed;
    vec3 diffraction = strength * fastDiffraction(N, T, V, L, orders);
    vec3 fill = metal + diffraction * (1.0 - 0.83 * rim);
    vec3 foil = fill / (1.0 + fill);
    foil += rim * rim * (0.025 + 0.080 * highlight8);
    return mix(background, foil, 1.0 - smoothstep(-antialias, antialias, edge));
}
