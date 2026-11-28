typedef float2 vec2;
typedef float3 vec3;
typedef float4 vec4;
#define vec2(x, y) ((float2)(x, y))
#define vec3(x, y, z) ((float3)(x, y, z))
#define vec4(x, y, z, w) ((float4)(x, y, z, w))

// MATERIAL_SOURCE

static float srgbComponent(float linear)
{
    linear = clamp(linear, 0.0f, 1.0f);
    return linear <= 0.0031308f ? 12.92f * linear
                               : 1.055f * pow(linear, 1.0f / 2.4f) - 0.055f;
}

__kernel void render_diffraction(__global uchar4 *rgba, int width, int height,
                                 float yaw, float pitch, float strength, int effort)
{
    int x = (int)get_global_id(0);
    int y = (int)get_global_id(1);
    vec2 pixel = vec2((float)x + 0.5f, (float)y + 0.5f);
    vec3 linear = diffractionPixel(pixel, vec2((float)width, (float)height),
                                   yaw, pitch, strength, effort);
    vec3 encoded = vec3(srgbComponent(linear.x), srgbComponent(linear.y),
                        srgbComponent(linear.z));
    rgba[(size_t)y * width + x] = convert_uchar4_sat_rte((float4)(encoded * 255.0f, 255.0f));
}
