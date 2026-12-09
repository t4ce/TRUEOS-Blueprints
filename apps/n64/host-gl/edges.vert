#version 430 core

layout(std430, binding = 0) readonly buffer Edges {
    uint words[];
};

const vec2 viewport_size = vec2(640.0, 480.0);
out float shade;
flat out vec3 tint;
uniform bool synthetic_depth;
uniform bool synthetic_color;

int signed_bits(uint value, uint bits) {
    uint mask = (1u << bits) - 1u;
    uint sign = 1u << (bits - 1u);
    uint v = value & mask;
    return int(v ^ sign) - int(sign);
}

float x_value(uint value) {
    return float(signed_bits(value, 28u)) / 65536.0;
}

float slope(uint value) {
    return float(signed_bits(value >> 2u, 28u)) / 65536.0;
}

void main() {
    uint base = uint(gl_InstanceID) * 8u;
    int yh = signed_bits(words[base + 1u], 14u);
    int ym = signed_bits(words[base + 1u] >> 16u, 14u);
    int yl = signed_bits(words[base], 14u);
    float major_x = x_value(words[base + 4u]);
    float major_slope = slope(words[base + 5u]);
    float upper_x = x_value(words[base + 6u]);
    float upper_slope = slope(words[base + 7u]);
    float lower_x = x_value(words[base + 2u]);
    float lower_slope = slope(words[base + 3u]);
    float top_base = float(yh & ~3);

    vec2 h0 = vec2(major_x + major_slope * (float(yh) - top_base), float(yh) * 0.25);
    vec2 m0 = vec2(upper_x + upper_slope * (float(yh) - top_base), float(yh) * 0.25);
    vec2 h1 = vec2(major_x + major_slope * (float(ym) - top_base), float(ym) * 0.25);
    vec2 m1 = vec2(upper_x + upper_slope * (float(ym) - top_base), float(ym) * 0.25);
    vec2 l0 = vec2(lower_x, float(ym) * 0.25);
    vec2 h2 = vec2(major_x + major_slope * (float(yl) - top_base), float(yl) * 0.25);
    vec2 l2 = vec2(lower_x + lower_slope * float(yl - ym), float(yl) * 0.25);

    vec2 vertices[12] = vec2[12](
        h0, m0, h1, h1, m0, m1,
        h1, l0, h2, h2, l0, l2
    );
    vec2 pixel = vertices[gl_VertexID];
    float z = synthetic_depth
        ? -0.8 + float((uint(gl_InstanceID) * 17u) % 1024u) * (1.6 / 1023.0)
        : 0.0;
    gl_Position = vec4(pixel.x / viewport_size.x * 2.0 - 1.0,
                       1.0 - pixel.y / viewport_size.y * 2.0, z, 1.0);
    shade = 0.30 + float((uint(gl_InstanceID) * 7u) % 13u) * 0.045;
    uint id = uint(gl_InstanceID);
    tint = synthetic_color
        ? vec3(0.35 + float((id * 3u) % 7u) * 0.10,
               0.35 + float((id * 5u + 2u) % 7u) * 0.10,
               0.35 + float((id * 2u + 4u) % 7u) * 0.10)
        : vec3(1.0);
}
