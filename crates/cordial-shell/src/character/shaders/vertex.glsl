layout(location = 0) in vec3 at;
layout(location = 1) in vec3 normal;
layout(location = 2) in vec2 uv;
uniform mat4 model, view, sun;
centroid out vec3 n, p;
centroid out vec2 t;
centroid out vec4 s;
void main() {
    vec4 w = model * vec4(at, 1.);
    p = w.xyz;
    n = mat3(model) * normal;
    t = uv;
    s = sun * w;
    gl_Position = view * w;
}
