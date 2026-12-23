// The logo. t is how open the surroundings are and how much of the sun is seen.
uniform vec3 stops[3];
uniform float shadow_strength, shadow_blur;     // of the character's shadow; the blur is its edge's width in the map's units
uniform float bevel_px;             // the front edge's radius in device pixels
float thrown(float facing) {        // wider while they are far: 64 taps on a turned grid
    float close = shadow(facing);
    if (shadow_blur <= 0. || outside()) return close;
    vec3 q = s.xyz * .5 + .5;
    float lit = 0.;
    for (int i = 0; i < 8; i++)
        for (int j = 0; j < 8; j++)
            lit += texture(shade, vec3(q.xy + mat2(.92, .39, -.39, .92) * (vec2(i, j) - 3.5) * shadow_blur / 8., q.z - .004));
    return mix(close, lit / 64., min(shadow_blur / .02, 1.));
}
void main() {
    // A flat logo is lit as a flat one.
    vec3 N = normalize(vec3(n.xy, n.z / max(extrusion * extrusion, 1e-4))), V = normalize(eye - p);
    // The flat logo's gradient and sheen, worked out for the pixel: no steps.
    vec2 u = (vec2(p.x, -p.y) * STUD - LOGO) / UNIT + 10.;
    float k = (u.x + u.y) / 800., sheen = .26 * (1. - clamp(dot(u, vec2(240., 400.)) / 217600. / .6, 0., 1.));
    vec3 plain = k < .45 ? mix(stops[0], stops[1], clamp(k / .45, 0., 1.)) : mix(stops[1], stops[2], clamp((k - .45) / .55, 0., 1.));
    plain = mix(plain, vec3(1.), sheen);
    vec3 base = mix(plain / 12.92, pow((plain + .055) / 1.055, vec3(2.4)), step(.04045, plain));

    float open = mix(1., t.x, extrusion), seen = mix(1., t.y, extrusion), touch = 1.;
    if (distance(p, low[CHEST_SLOT].xyz) < 5.) for (int i = 0; i < CHEST_SLOT; i++) touch *= near(N, i);
    float facing = max(dot(N, light), 0.), lit = facing > 0. && seen > 0. ? seen * mix(1., thrown(facing), shadow_strength) : 0.;
    vec3 around = mix(vec3(.30, .29, .30), vec3(.56, .57, .60), N.y * .5 + .5);
    float o = open * mix(1., touch, shadow_strength);
    // Light between bright walls stays colourful.
    vec3 bounced = o / (1. - .75 * base * (1. - o));
    // The front is a touch brighter towards the lamp.
    float lamp = 1.025 + .035 * dot(p.xy * STUD - vec2(760., -400.), vec2(.0016, .0024)) * N.z;
    vec3 c = base * lamp * (around * bounced + vec3(1., .97, .92) * .84 * facing * lit);

    // The clear coat. How far the reflection moves across a pixel comes from the
    // edge's radius: derivatives are noisy in such thin triangles.
    float blur = .06 + (N.z > .02 && N.z < .9995 ? min(1.7 / (bevel_px * N.z), .5) : 0.);
    float f = .05 + .33 * pow(1. - max(dot(N, V), 0.), 5.);
    f *= mix(1., .55, smoothstep(.9, 1., N.z));
    colour = finish(mix(c, studio(reflect(-V, N), blur) * mix(o * o, 1., .15) * mix(.35, 1., lit * .5 + .5), f));
    colour.rgb = mix(plain, colour.rgb, extrusion);
}
