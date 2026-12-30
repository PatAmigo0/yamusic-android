precision highp float;

uniform float vTime;
uniform float vAlpha;
uniform float vBlobsAlpha;
uniform vec2 vScreenSize;
uniform float vSceneOffsetY;
uniform float vAudio[3];
uniform vec3 vColor[6];

// Beyond this distance from the center, in screen heights, the wave is exactly black:
// wave_gl.rs repaints only this part of the screen. Keep in step with Scene::own there.
const float REACH = 0.36;

// Slow currents drag neighbouring points apart, so colours flow into each other in tongues.
vec2 current(vec2 p, float t) {
    p += 0.034 * vec2(sin(p.y * 13.0 + t * 0.9), sin(p.x * 12.0 - t * 0.7));
    p += 0.020 * vec2(sin(p.y * 27.0 - t * 1.3), sin(p.x * 25.0 + t * 1.1));
    return p;
}

void main() {
    vec2 uv = gl_FragCoord.xy / vScreenSize;
    float aspect = vScreenSize.x / vScreenSize.y;
    vec2 p = vec2((uv.x - 0.5) * aspect, uv.y - 0.5 + vSceneOffsetY);
    float t = vTime;

    float beat = clamp(vAudio[0], 0.0, 1.0);
    float voice = clamp(vAudio[1], 0.0, 1.0);
    float shimmer = clamp(vAudio[1] * 0.6 + vAudio[2] * 0.4, 0.0, 1.0);

    // The closest drop gives a point its colour, equal ones share it: drops merge like liquid.
    vec2 q = mix(p, current(p, t), 1.0 + 0.28 * shimmer);
    vec3 paint = vec3(0.0);
    float share = 0.0;
    float body = 0.0;
    for (int i = 0; i < 3; i++) {
        float fi = float(i);
        float turn = t * (0.42 - fi * 0.07) + fi * 2.094;
        float away = 0.068 + 0.030 * sin(t * 0.53 + fi * 2.4) + 0.010 * beat;
        vec2 c = away * vec2(cos(turn) * 0.85, sin(turn));
        float r = 0.118 + 0.022 * beat + 0.018 * sin(t * 0.7 + fi * 1.9);
        vec2 d = (q - c) / r;
        float drop = exp(-dot(d, d));
        // Each drop has two shades that roll over inside it.
        float side = 0.5 + 0.5 * sin(d.x * 1.3 + d.y * 0.9 + t * 0.8 + fi * 2.1);
        vec3 tint = mix(vColor[i * 2], vColor[i * 2 + 1], side);
        float weight = drop * drop + 0.0001;
        paint += tint * weight;
        share += weight;
        body += drop;
    }
    paint /= share;

    float far = length(p);
    float edge = smoothstep(REACH, REACH * 0.45, far);

    // Folds of silk: light glides over the same currents that carry the colours.
    float fold = sin(q.x * 21.0 + 2.6 * sin(q.y * 11.0 - t * 0.55) + t * 0.45)
        + sin(q.y * 17.0 - 2.2 * sin(q.x * 9.0 + t * 0.4) - t * 0.35);
    float crest = pow(0.5 + 0.25 * fold, 4.0);
    float dip = 0.5 - 0.25 * fold;

    vec3 hue = mix(paint, vec3(1.0), (0.12 + 0.08 * beat) * smoothstep(0.85, 2.0, body));
    float luma = dot(hue, vec3(0.2126, 0.7152, 0.0722));
    hue = clamp(mix(vec3(luma), hue, 1.18 + 0.14 * beat), 0.0, 1.0);
    float solid = 1.0 - exp(-body * body * (2.2 + 0.7 * beat));
    vec3 col = hue * solid * (1.06 - 0.42 * dip * dip);
    col += (hue * 0.7 + 0.3) * crest * solid * (0.34 + 0.35 * shimmer);

    // Rays come out from behind the blob; whole multiples of the angle leave no seam.
    float angle = atan(p.y, p.x);
    float rays = 0.40 + 0.26 * sin(angle * 5.0 + t * 0.31) + 0.20 * sin(angle * 9.0 - t * 0.43 + 1.7)
        + 0.14 * sin(angle * 16.0 + t * 0.27 + 4.0);
    rays = pow(clamp(rays, 0.0, 1.0), 3.0);
    float around = 0.5 + 0.5 * sin(angle * 2.0 + t * 0.23);
    vec3 beam = mix(mix(vColor[0], vColor[2], around), vColor[4], 0.5 + 0.5 * sin(angle * 3.0 - t * 0.19));
    // In the middle all of them would meet in one point.
    float outside = (1.0 - 0.72 * solid) * smoothstep(0.03, 0.15, far);
    col += beam * rays * exp(-far * (7.5 - 2.5 * voice)) * (1.55 + 0.9 * beat) * outside;

    // A halo joins the blob and the rays.
    col += mix(paint, beam, 0.5) * exp(-far * far * 26.0) * (0.22 + 0.18 * beat) * outside;
    // Bright spots roll off to white softly instead of being cut.
    vec3 over = max(col - 0.75, 0.0);
    col = (min(col, 0.75) + 0.25 * (1.0 - exp(-over * 2.6)) + 0.10 * dot(over, vec3(0.33))) * edge;

    float glow = smoothstep(0.55, 0.0, uv.y) * 0.16;
    col += (1.0 - exp(-1.8 * glow)) * mix(vColor[1], vColor[3], uv.x);

    // Without grain dark slopes break into steps.
    float grain = fract(sin(dot(gl_FragCoord.xy, vec2(12.9898, 78.233))) * 43758.5453) - 0.5;
    col += grain / 200.0 * step(0.002, max(col.r, max(col.g, col.b)));

    gl_FragColor = vec4(clamp(col, 0.0, 1.0) * vBlobsAlpha * vAlpha, 1.0);
}
