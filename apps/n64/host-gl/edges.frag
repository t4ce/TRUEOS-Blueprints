#version 430 core
in float shade;
flat in vec3 tint;
out vec4 color;
uniform bool synthetic_texture;
uniform sampler2D checker;
uniform float texture_offset;

void main() {
    float pattern = synthetic_texture
        ? 0.35 + 0.65 * texture(checker, gl_FragCoord.xy / 64.0 + vec2(texture_offset, 0.0)).r
        : 1.0;
    color = vec4(tint * shade * pattern, 1.0);
}
