// Each work item locates the frontmost triangle in its 16-pixel tile and shades
// the resting avatar at that exact normal and texture coordinate.
typedef struct {
    float4 a, b, c;
    float4 na, nb, nc;
    float4 uv_ab, uv_c;
    float4 tangent, bitangent;
} Triangle;

float cross2(float2 a, float2 b) { return a.x * b.y - a.y * b.x; }

float3 linear_rgb(float3 srgb) {
    return select(pow((srgb + 0.055f) / 1.055f, (float3)(2.4f)),
                  srgb / 12.92f, srgb <= 0.04045f);
}

float3 srgb_rgb(float3 linear) {
    linear = clamp(linear, 0.0f, 1.0f);
    return select(1.055f * pow(linear, (float3)(1.0f / 2.4f)) - 0.055f,
                  12.92f * linear, linear <= 0.0031308f);
}

float4 texel(global const uchar4 *image, float2 uv, int size) {
    float2 at = clamp(uv * size - 0.5f, 0.0f, (float)(size - 1));
    int2 lo = convert_int2(at);
    int2 hi = min(lo + 1, (int2)(size - 1));
    float2 f = at - convert_float2(lo);
    float4 a = mix(convert_float4(image[lo.y * size + lo.x]),
                   convert_float4(image[lo.y * size + hi.x]), f.x);
    float4 b = mix(convert_float4(image[hi.y * size + lo.x]),
                   convert_float4(image[hi.y * size + hi.x]), f.x);
    return mix(a, b, f.y) / 255.0f;
}

kernel void face_light(global const Triangle *triangles,
                       global const int *tile_ranges,
                       global const int *tile_triangles,
                       global const uchar4 *base,
                       global const uchar4 *normals,
                       global uchar4 *output,
                       int extent, int tex_size, float normal_strength,
                       float light_x) {
    int x = get_global_id(0), y = get_global_id(1);
    int tile = (y / 16) * (extent / 16) + x / 16;
    float2 p = (float2)(x + 0.5f, y + 0.5f);
    int closest = -1;
    float z = INFINITY;
    float3 bary = (float3)(0.0f);
    for (int i = tile_ranges[tile]; i < tile_ranges[tile + 1]; ++i) {
        int id = tile_triangles[i];
        global const Triangle *triangle = triangles + id;
        float2 q = p - triangle->a.xy;
        float2 ab = triangle->b.xy - triangle->a.xy;
        float2 ac = triangle->c.xy - triangle->a.xy;
        float inverse = 1.0f / cross2(ab, ac);
        float b = cross2(q, ac) * inverse;
        float c = cross2(ab, q) * inverse;
        float a = 1.0f - b - c;
        float depth = a * triangle->a.z + b * triangle->b.z + c * triangle->c.z;
        if (min(a, min(b, c)) >= 0.0f && depth < z) {
            z = depth;
            closest = id;
            bary = (float3)(a, b, c);
        }
    }
    if (closest < 0) {
        output[y * extent + x] = (uchar4)(42, 64, 88, 255);
        return;
    }

    global const Triangle *t = triangles + closest;
    float2 uv = t->uv_ab.xy * bary.x + t->uv_ab.zw * bary.y + t->uv_c.xy * bary.z;
    float3 n = normalize(t->na.xyz * bary.x + t->nb.xyz * bary.y + t->nc.xyz * bary.z);
    int material = (int)t->a.w;
    float3 color = (float3)(0.90f, 0.72f, 0.62f);
    if (material == 3) {
        float4 albedo = texel(base, uv, tex_size);
        color = mix(color, albedo.xyz, albedo.w);
        float3 ts = texel(normals, uv, tex_size).xyz * 2.0f - 1.0f;
        float3 u = t->tangent.xyz - n * dot(n, t->tangent.xyz);
        if (dot(u, u) > 1e-12f) {
            u = normalize(u);
            float3 v = cross(n, u);
            v *= dot(v, t->bitangent.xyz) < 0.0f ? -1.0f : 1.0f;
            float3 mapped = normalize(u * ts.x + v * ts.y + n * ts.z);
            n = normalize(mix(n, mapped, normal_strength));
        }
    } else if (material == 6) {
        color = (float3)(0.33f, 0.24f, 0.49f);
    } else if (material == 0) {
        color = (float3)(0.85f, 0.77f, 0.72f);
    } else if (material == 1) {
        color = (float3)(0.29f, 0.12f, 0.43f);
    } else if (material == 2) {
        color = (float3)(0.95f, 0.88f, 0.98f);
    }
    float3 light = normalize((float3)(light_x, 0.36f, -0.75f));
    float3 half_light = normalize(light + (float3)(0, 0, -1));
    float facing = max(dot(n, light), 0.0f);
    float light_energy = 0.62f + 0.38f * facing;
    float sheen = material == 3 ? 0.038f * pown(max(dot(n, half_light), 0.0f), 16) * facing : 0.0f;
    float3 result = srgb_rgb(linear_rgb(color) * light_energy + sheen);
    output[y * extent + x] = convert_uchar4_sat_rte((float4)(result, 1.0f) * 255.0f);
}
