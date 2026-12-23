// The character. skin is read as linear light. A texel that is not there is a
// hole: hair is often cut out this way.
uniform sampler2D skin;
uniform int own;                    // the chest or head this part is or is worn on
void main() {
    vec4 worn = texture(skin, t);
    if (worn.a < .25) discard;
    vec3 N = normalize(n), V = normalize(eye - p);
    float facing = dot(N, light), lit = max(facing, 0.) * shadow(facing), o = near(N, 0);
    for (int i = CHEST_SLOT; i < CAPSULES; i++) if (i != own) o *= near(N, i);
    o = mix(1., o, .75);
    vec3 around = mix(vec3(.30, .29, .30), vec3(.60, .62, .67), N.y * .5 + .5);
    vec3 c = worn.rgb * (around * o + vec3(1., .95, .88) * .76 * lit);
    float f = .022 + .16 * pow(1. - max(dot(N, V), 0.), 5.);
    c += studio(reflect(-V, N), .55) * f * o * mix(.4, 1., lit);
    // White that is brighter than .75 only comes near 1, or white shoes in the sun
    // are one patch. By the darkest of the three colours, so only for white: a
    // yellow hat lost its shine, and with each colour for itself turned green.
    float least = min(min(c.r, c.g), c.b), over = least - .75;
    if (over > 0.) c *= (.75 + .25 * over / (over + .25)) / least;
    colour = finish(c);
}
