// What logo.glsl and skin.glsl both begin with. shade is the shadow map. The
// studio they reflect is a formula: soft boxes and a horizon.
centroid in vec3 n, p;
centroid in vec2 t;
centroid in vec4 s;
out vec4 colour;
uniform sampler2DShadow shade;
uniform vec3 light, eye;
uniform vec2 drift;                 // the studio's turn, as a cosine and a sine
uniform float extrusion;
// The body as capsules: one end and the radius, the other end. Those before
// CHEST_SLOT come near the logo, then there are the chest and the head.
uniform vec4 low[CAPSULES], high[CAPSULES];

bool outside() { return any(greaterThan(abs(s.xy), vec2(.97))); }
float shadow(float facing) {        // 16 taps, each already blended over four texels
    if (outside()) return 1.;
    vec3 q = s.xyz * .5 + .5;
    q.z -= .002 + .006 * (1. - max(facing, 0.));
    float lit = 0., wide = 4.5 / float(textureSize(shade, 0).x);
    for (int i = -1; i < 3; i++)
        for (int j = -1; j < 3; j++) lit += texture(shade, vec3(q.xy + (vec2(i, j) - .5) * wide, q.z));
    return lit / 16.;
}
float near(vec3 N, int i) {         // what a capsule leaves of the light around
    vec3 a = p - low[i].xyz, b = high[i].xyz - low[i].xyz;
    vec3 v = b * clamp(dot(a, b) / dot(b, b), 0., 1.) - a;
    float d = dot(v, v), r = low[i].w;
    return 1. - clamp(dot(N, v) / sqrt(d) * .8 + .2, 0., 1.) * min(r * r / d, 1.);
}
float box(vec3 R, vec3 to, vec3 across, vec2 half_, float blur) {   // a soft box seen in direction R
    float f = dot(R, to);
    if (f < .05) return 0.;
    vec2 e = abs(vec2(dot(R, across), dot(R, cross(to, across))) / f) - half_;
    e = 1. - smoothstep(vec2(-blur / f), vec2(blur / f), e);
    return e.x * e.y;
}
vec3 studio(vec3 R, float blur) {
    R.xz = mat2(drift.x, drift.y, -drift.y, drift.x) * R.xz;
    // The floor and the wall.
    vec3 c = mix(vec3(.04, .035, .04), vec3(.20, .22, .26), smoothstep(-.25 - blur, .35 + blur, R.y));
    // Over the right shoulder, where the sun is.
    c += vec3(9.0, 8.6, 8.0) * box(R, light, normalize(vec3(light.z, 0., -light.x)), vec2(.26, .24), blur);
    // A long strip above, fading to the left.
    vec3 to = vec3(-.17, .985, 0.), across = vec3(.985, .17, 0.);
    c += vec3(8.6, 8.8, 9.2) * box(R, to, across, vec2(1.3, .27), blur) * (.25 + .75 * smoothstep(-.55, .25, dot(R, across)));
    // A cool one on the left, a window behind for the ledges, a faint band over the front.
    c += vec3(3.0, 3.4, 4.2) * box(R, vec3(-.94, .1, .33), vec3(0., .957, -.29), vec2(1.1, .16), blur);
    c += vec3(.9, .87, .84) * box(R, vec3(-.13, .31, -.942), vec3(.99, 0., -.137), vec2(.07, .30), blur + .05);
    c += vec3(.42) * box(R, vec3(-.166, -.098, .981), vec3(.853, .489, .193), vec2(.045, .6), blur);
    return c;
}
vec4 finish(vec3 c) {               // to sRGB, with a grain of one step against bands
    float grain = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(.06711056, .00583715)))) - .5;
    return vec4(mix(c * 12.92, 1.055 * pow(max(c, vec3(1e-5)), vec3(1. / 2.4)) - .055, step(.0031308, c)) + grain / 255., 1.);
}
