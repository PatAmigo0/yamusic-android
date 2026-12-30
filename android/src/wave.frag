precision highp float;

uniform float vTime;
uniform float vAlpha;
uniform float vBlobsAlpha;
uniform vec2 vScreenSize;
uniform float vSceneOffsetY;
uniform float vAudio[3];
uniform vec3 vColor[6];

// Beyond this distance from the center, in screen heights, the blob is exactly black:
// wave_gl.rs repaints only this part of the screen. Keep in step with Scene::own there.
const float REACH = 0.32;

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
    float shimmer = clamp(vAudio[1] * 0.6 + vAudio[2] * 0.4, 0.0, 1.0);

    // The closest drop gives a point its colour, equal ones share it: drops merge like liquid.
    vec2 q = mix(p, current(p, t), 1.0 + 0.28 * shimmer);
    vec3 paint = vec3(0.0);
    float share = 0.0;
    float body = 0.0;
    for (int i = 0; i < 3; i++) {
        float fi = float(i);
        float turn = t * (0.42 - fi * 0.07) + fi * 2.094;
        float away = 0.070 + 0.030 * sin(t * 0.53 + fi * 2.4) + 0.010 * beat;
        vec2 c = away * vec2(cos(turn) * 0.85, sin(turn));
        float r = 0.125 + 0.022 * beat + 0.018 * sin(t * 0.7 + fi * 1.9);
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
    float edge = smoothstep(REACH, REACH * 0.52, length(p));
    // Where the drops lie on each other the colour gets brighter and richer.
    vec3 hue = mix(paint / share, vec3(1.0), (0.22 + 0.10 * beat) * smoothstep(0.85, 2.0, body));
    float luma = dot(hue, vec3(0.2126, 0.7152, 0.0722));
    hue = clamp(mix(vec3(luma), hue, 1.18 + 0.14 * beat), 0.0, 1.0);
    vec3 col = hue * (1.0 - exp(-body * body * (2.35 + 0.65 * beat))) * edge;

    float glow = smoothstep(0.55, 0.0, uv.y) * 0.16;
    col += (1.0 - exp(-1.8 * glow)) * mix(vColor[1], vColor[3], uv.x);

    gl_FragColor = vec4(col * vBlobsAlpha * vAlpha, 1.0);
}
