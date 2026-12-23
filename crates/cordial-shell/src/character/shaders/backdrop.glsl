// The logo's shadow on the page behind it, from how far its outline is.
in vec2 q;
out vec4 colour;
uniform float extrusion;
float box(vec2 p, vec2 b, float r) {
    vec2 u = abs(p) - b + r;
    return length(max(u, 0.)) + min(max(u.x, u.y), 0.) - r;
}
void main() {
    vec2 u = (vec2(q.x, -q.y) * STUD - LOGO + vec2(14., -20.)) / UNIT - 190.;
    u = vec2(u.x * TILT.x + u.y * TILT.y, -u.x * TILT.y + u.y * TILT.x);
    float d = max(max(box(u, vec2(150.), 40.), 12. - abs(u.y)), -box(u, vec2(50.), 18.));
    colour = vec4(0., 0., 0., (1. - smoothstep(-16., 16., d)) * .30 * extrusion);
}
