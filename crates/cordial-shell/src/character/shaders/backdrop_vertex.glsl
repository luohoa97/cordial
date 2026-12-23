layout(location = 0) in vec3 at;
uniform mat4 view;
out vec2 q;
void main() {
    q = at.xy;
    gl_Position = view * vec4(at, 1.);
}
