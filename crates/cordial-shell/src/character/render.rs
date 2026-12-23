//! Drawing the logo and the character with OpenGL: the character into a shadow
//! map, then the picture with four samples a pixel.
//!
//! Every method wants the context the renderer was made in to be current. What
//! the picture looks like is in `look.rs`.

use std::ffi::{c_int, c_void};
use std::ptr::null;

use libadwaita::gtk::gdk;
use libadwaita::prelude::*;

use crate::branding::Brand;

use super::gl::{self, Gl};
use super::model::{Avatar, Corner, Part, Picture};
use super::rig::{self, Mat, Rig};
use super::{entrance, look};

/// Samples a pixel. Every driver with OpenGL ES 3.0 has four.
const SAMPLES: c_int = 4;

/// A part of the character.
struct Thing {
    part: usize,
    array: u32,
    corners: c_int,
    texture: u32,
    own: i32,
}

/// A program and where it keeps what changes between frames.
struct Program {
    id: u32,
    view: c_int,
    model: c_int,
    sun: c_int,
    own: c_int,
    grown: c_int,
    there: c_int,
    soft: c_int,
    rounded: c_int,
    drift: c_int,
    low: c_int,
    high: c_int,
}

/// What is drawn into before the samples of a pixel are put together.
#[derive(Default)]
struct Canvas {
    size: (c_int, c_int),
    framebuffer: u32,
    colour: u32,
    depth: u32,
}

/// What the programs are told of one frame.
struct Frame {
    sun: Mat,
    grown: f64,
    there: f64,
    soft: f64,
    /// The front edge's radius in device pixels.
    rounded: f64,
    drift: (f64, f64),
    low: [[f32; 4]; rig::CAPSULES],
    high: [[f32; 4]; rig::CAPSULES],
    /// None while the character is not there.
    parts: Vec<Mat>,
}

pub struct Renderer {
    gl: Gl,
    rig: Rig,
    skin: Program,
    stand: Program,
    page: Program,
    cast: Program,
    things: Vec<Thing>,
    logo: (u32, c_int),
    sheet: u32,
    shadows: (u32, u32),
    canvas: Canvas,
    arrays: Vec<u32>,
    buffers: Vec<u32>,
    textures: Vec<u32>,
}

/// The driver's name for what draws, when the context can draw this at all.
pub fn driver(context: &gdk::GLContext) -> Result<String, String> {
    let (version, es) = (context.version(), context.uses_es());
    if version < if es { (3, 0) } else { (3, 3) } || context.is_legacy() {
        return Err(format!("OpenGL{} {}.{} is too old", if es { " ES" } else { "" }, version.0, version.1));
    }
    context.make_current();
    let gl = Gl::load().ok_or("no libepoxy")?;
    // SAFETY: the context is current and new enough, and the answer is a string
    // that lives as long as it does.
    let name = unsafe {
        let name = gl.glGetString(gl::RENDERER);
        if name.is_null() {
            return Err("no name for the driver".into());
        }
        std::ffi::CStr::from_ptr(name.cast()).to_string_lossy().into_owned()
    };
    Ok(name)
}

fn floats(m: &Mat) -> [f32; 16] {
    std::array::from_fn(|i| m[i / 4][i % 4] as f32)
}

impl Renderer {
    /// Everything goes to the graphics card here and stays there until
    /// [`Renderer::delete`].
    pub fn new(context: &gdk::GLContext, avatar: &Avatar, brand: Brand) -> Result<Renderer, String> {
        driver(context)?;
        let gl = Gl::load().ok_or("no libepoxy")?;
        // Only the shapes differ between the two, not a function used here.
        let version = if context.uses_es() {
            "#version 300 es\nprecision highp float;\nprecision highp sampler2DShadow;\n"
        } else {
            "#version 330 core\n"
        };
        let version = [version, &look::constants()].concat();
        let skin = program(&gl, &version, look::VERTEX, &[look::SHARED, look::SKIN].concat())?;
        let stand = program(&gl, &version, look::VERTEX, &[look::SHARED, look::STAND].concat())?;
        let page = program(&gl, &version, look::BEHIND, look::PAGE)?;
        let cast = program(&gl, &version, look::VERTEX, look::NOTHING)?;
        let (mut arrays, mut buffers) = (Vec::new(), Vec::new());
        let mut upload = |corners: &[Corner], order: &[u16]| {
            let (array, made) = upload(&gl, corners, order);
            arrays.push(array);
            buffers.extend(made);
            array
        };
        let solid = look::logo();
        let logo = (upload(&solid.corners, &solid.order), solid.order.len() as c_int);
        let sheet = upload(&look::sheet(), &[]);
        let textures: Vec<u32> = avatar.pictures.iter().map(|p| picture(&gl, p)).collect();
        let thing = |(part, p): (usize, &Part)| {
            let texture = *textures.get(p.picture?)?;
            let (array, corners) = (upload(&p.corners, &[]), p.corners.len() as c_int);
            Some(Thing { part, array, corners, texture, own: avatar.rig.own(part) })
        };
        let things = avatar.parts.iter().enumerate().filter_map(thing).collect();
        let shadows = shadow_map(&gl);
        let [light, eye] = [rig::unit(look::LIGHT), look::eye()].map(|v| v.map(|c| c as f32));
        // SAFETY: the context is current, the programs are its own, and there are
        // three colours of three.
        unsafe {
            for program in [&skin, &stand] {
                gl.glUseProgram(program.id);
                gl.glUniform3f(uniform(&gl, program.id, "light"), light[0], light[1], light[2]);
                gl.glUniform3f(uniform(&gl, program.id, "eye"), eye[0], eye[1], eye[2]);
                gl.glUniform1i(uniform(&gl, program.id, "skin"), 0);
                gl.glUniform1i(uniform(&gl, program.id, "shade"), 1);
            }
            gl.glUniform3fv(uniform(&gl, stand.id, "stops"), 3, look::stops(brand).as_ptr());
        }
        let (rig, canvas) = (avatar.rig.clone(), Canvas::default());
        let made = Renderer {
            gl,
            rig,
            skin,
            stand,
            page,
            cast,
            things,
            logo,
            sheet,
            shadows,
            canvas,
            arrays,
            buffers,
            textures,
        };
        made.checked()?;
        Ok(made)
    }

    fn frame(&self, t: f64, rounded: f64) -> Frame {
        let now = entrance::state(t);
        let mut frame = Frame {
            sun: look::sun(now.drop),
            grown: now.grown,
            there: 0.0,
            soft: now.soft / (2.0 * look::REACH),
            rounded,
            // The studio sways a little, or the coat would look painted on.
            drift: ((std::f64::consts::TAU * t.max(0.0) / rig::LENGTH).sin() * 2.5).to_radians().sin_cos(),
            // Far away and with no thickness.
            low: [[1e3, 1e3, 1e3, 0.0]; rig::CAPSULES],
            high: [[1e3 + 1.0, 1e3, 1e3, 0.0]; rig::CAPSULES],
            parts: Vec::new(),
        };
        if now.body {
            let seat = look::seat(now.drop);
            frame.there = now.there;
            frame.parts = self.rig.pose(t.max(0.0), &now.air).iter().map(|m| rig::mul(&seat, m)).collect();
            for c in self.rig.capsules() {
                let [[x, y, z], [a, b, d]] = c.ends.map(|p| rig::at(&frame.parts[c.part], p));
                frame.low[c.slot] = [x, y, z, c.radius * look::SIZE].map(|v| v as f32);
                frame.high[c.slot] = [a, b, d, 0.0].map(|v| v as f32);
            }
        }
        frame
    }

    /// Draw into the framebuffer that is bound, which has to have one sample a
    /// pixel. What the picture leaves free becomes transparent.
    ///
    /// `t` is seconds since the entrance began, `region` the left, top, width and
    /// height of the page that is shown, in the pixels of the 1024x754 page, and
    /// `size` the framebuffer's.
    pub fn draw(&mut self, t: f64, region: [f64; 4], size: (c_int, c_int)) -> Result<(), String> {
        let frame = self.frame(t, look::ROUND * f64::from(size.0) / region[2]);
        let view = look::view(region);
        let gl = &self.gl;
        let mut into = 0;
        // SAFETY: asks for one number.
        unsafe { gl.glGetIntegerv(gl::DRAW_FRAMEBUFFER_BINDING, &mut into) };
        if self.canvas.size != size {
            self.canvas.delete(gl);
            self.canvas = Canvas::new(gl, size, SAMPLES)?;
        }
        // SAFETY: the names are this renderer's own, made in this context.
        unsafe {
            gl.glEnable(gl::DEPTH_TEST);
            gl.glBindFramebuffer(gl::FRAMEBUFFER, self.shadows.0);
            gl.glViewport(0, 0, look::SHADOWS, look::SHADOWS);
            gl.glClear(gl::DEPTH_BUFFER_BIT);
            self.person(&self.cast, &frame.sun, &frame);

            gl.glActiveTexture(gl::TEXTURE1);
            gl.glBindTexture(gl::TEXTURE_2D, self.shadows.1);
            gl.glBindFramebuffer(gl::FRAMEBUFFER, self.canvas.framebuffer);
            gl.glViewport(0, 0, size.0, size.1);
            gl.glClearColor(0.0, 0.0, 0.0, 0.0);
            gl.glClear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT);
            self.person(&self.skin, &view, &frame);

            self.begin(&self.stand, &view, &frame);
            // Never 0, or what faces the viewer would have no normal.
            let mut flat = rig::UNMOVED;
            flat[2][2] = frame.grown.max(1e-3);
            gl.glUniformMatrix4fv(self.stand.model, 1, 1, floats(&flat).as_ptr());
            gl.glBindVertexArray(self.logo.0);
            gl.glDrawElements(gl::TRIANGLES, self.logo.1, gl::UNSIGNED_SHORT, null());

            self.begin(&self.page, &view, &frame);
            gl.glBindVertexArray(self.sheet);
            gl.glDrawArrays(gl::TRIANGLE_STRIP, 0, 4);
            gl.glBindVertexArray(0);

            gl.glBindFramebuffer(gl::READ_FRAMEBUFFER, self.canvas.framebuffer);
            gl.glBindFramebuffer(gl::DRAW_FRAMEBUFFER, into as u32);
            let (w, h) = size;
            gl.glBlitFramebuffer(0, 0, w, h, 0, 0, w, h, gl::COLOR_BUFFER_BIT, gl::NEAREST);
            gl.glBindFramebuffer(gl::FRAMEBUFFER, into as u32);
        }
        self.checked()
    }

    /// # Safety
    /// The context has to be current.
    unsafe fn begin(&self, program: &Program, view: &Mat, frame: &Frame) {
        let (gl, count) = (&self.gl, rig::CAPSULES as c_int);
        // SAFETY: every matrix is sixteen floats, every list as long as it says,
        // and both outlive their call.
        unsafe {
            gl.glUseProgram(program.id);
            gl.glUniformMatrix4fv(program.view, 1, 1, floats(view).as_ptr());
            gl.glUniformMatrix4fv(program.sun, 1, 1, floats(&frame.sun).as_ptr());
            gl.glUniform1f(program.grown, frame.grown as f32);
            gl.glUniform1f(program.there, frame.there as f32);
            gl.glUniform1f(program.soft, frame.soft as f32);
            gl.glUniform1f(program.rounded, frame.rounded as f32);
            gl.glUniform2f(program.drift, frame.drift.1 as f32, frame.drift.0 as f32);
            gl.glUniform4fv(program.low, count, frame.low.as_ptr().cast());
            gl.glUniform4fv(program.high, count, frame.high.as_ptr().cast());
        }
    }

    /// # Safety
    /// The context has to be current, with the framebuffer to draw into bound.
    unsafe fn person(&self, program: &Program, view: &Mat, frame: &Frame) {
        let gl = &self.gl;
        // SAFETY: as in `begin`, and the arrays hold as many corners as were
        // uploaded.
        unsafe {
            self.begin(program, view, frame);
            gl.glActiveTexture(gl::TEXTURE0);
            for thing in &self.things {
                let Some(at) = frame.parts.get(thing.part) else { continue };
                gl.glUniformMatrix4fv(program.model, 1, 1, floats(at).as_ptr());
                gl.glUniform1i(program.own, thing.own);
                gl.glBindTexture(gl::TEXTURE_2D, thing.texture);
                gl.glBindVertexArray(thing.array);
                gl.glDrawArrays(gl::TRIANGLES, 0, thing.corners);
            }
        }
    }

    /// Wait until the graphics card is done, to see how long it takes.
    pub fn finish(&self) {
        // SAFETY: takes nothing and returns nothing.
        unsafe { self.gl.glFinish() };
    }

    fn checked(&self) -> Result<(), String> {
        // SAFETY: asks for one number.
        match unsafe { self.gl.glGetError() } {
            0 => Ok(()),
            error => Err(format!("OpenGL error {error:#06x}")),
        }
    }

    /// GTK's contexts share what is made in them, so ending the context would
    /// not free any of it.
    pub fn delete(self) {
        let gl = &self.gl;
        self.canvas.delete(gl);
        let textures: Vec<u32> = self.textures.iter().copied().chain([self.shadows.1]).collect();
        // SAFETY: each list is as long as it says, and nothing in it is used again.
        unsafe {
            gl.glDeleteVertexArrays(self.arrays.len() as c_int, self.arrays.as_ptr());
            gl.glDeleteBuffers(self.buffers.len() as c_int, self.buffers.as_ptr());
            gl.glDeleteTextures(textures.len() as c_int, textures.as_ptr());
            gl.glDeleteFramebuffers(1, &self.shadows.0);
            for program in [&self.skin, &self.stand, &self.page, &self.cast] {
                gl.glDeleteProgram(program.id);
            }
        }
    }
}

fn program(gl: &Gl, version: &str, vertex: &str, fragment: &str) -> Result<Program, String> {
    // SAFETY: each text is handed over with its length, the log is no longer
    // than its buffer, and the names end in a NUL.
    unsafe {
        let id = gl.glCreateProgram();
        for (kind, text) in [(gl::VERTEX_SHADER, vertex), (gl::FRAGMENT_SHADER, fragment)] {
            let (text, shader) = ([version, text].concat(), gl.glCreateShader(kind));
            gl.glShaderSource(shader, 1, &text.as_ptr().cast(), &(text.len() as c_int));
            gl.glCompileShader(shader);
            let mut good = 0;
            gl.glGetShaderiv(shader, gl::COMPILE_STATUS, &mut good);
            if good == 0 {
                let (mut log, mut length) = (vec![0u8; 1024], 0);
                gl.glGetShaderInfoLog(shader, log.len() as c_int, &mut length, log.as_mut_ptr().cast());
                log.truncate(length.max(0) as usize);
                gl.glDeleteShader(shader);
                gl.glDeleteProgram(id);
                return Err(format!("a shader was refused: {}", String::from_utf8_lossy(&log)));
            }
            gl.glAttachShader(id, shader);
            // Goes with the program it is attached to.
            gl.glDeleteShader(shader);
        }
        gl.glLinkProgram(id);
        let mut good = 0;
        gl.glGetProgramiv(id, gl::LINK_STATUS, &mut good);
        if good == 0 {
            gl.glDeleteProgram(id);
            return Err("the shaders do not go together".into());
        }
        let at = |name| uniform(gl, id, name);
        Ok(Program {
            id,
            view: at("view"),
            model: at("model"),
            sun: at("sun"),
            own: at("own"),
            grown: at("grown"),
            there: at("there"),
            soft: at("soft"),
            rounded: at("rounded"),
            drift: at("drift"),
            low: at("low"),
            high: at("high"),
        })
    }
}

/// -1 for one the program does not have, and OpenGL then skips setting it.
///
/// # Safety
/// The program has to be one of the current context's.
unsafe fn uniform(gl: &Gl, program: u32, name: &str) -> c_int {
    let name = std::ffi::CString::new(name).unwrap_or_default();
    // SAFETY: a `CString` ends in a NUL.
    unsafe { gl.glGetUniformLocation(program, name.as_ptr()) }
}

/// The array and its buffers. An empty `order` is for corners drawn as they come.
fn upload(gl: &Gl, corners: &[Corner], order: &[u16]) -> (u32, [u32; 2]) {
    let (mut array, mut buffers) = (0, [0; 2]);
    let stride = std::mem::size_of::<Corner>();
    // SAFETY: OpenGL copies the corners before the call returns, and the three
    // attributes lie inside one corner.
    unsafe {
        gl.glGenVertexArrays(1, &mut array);
        gl.glGenBuffers(2, buffers.as_mut_ptr());
        gl.glBindVertexArray(array);
        gl.glBindBuffer(gl::ARRAY_BUFFER, buffers[0]);
        let size = std::mem::size_of_val(corners) as isize;
        gl.glBufferData(gl::ARRAY_BUFFER, size, corners.as_ptr().cast(), gl::STATIC_DRAW);
        if !order.is_empty() {
            gl.glBindBuffer(gl::ELEMENT_ARRAY_BUFFER, buffers[1]);
            let size = std::mem::size_of_val(order) as isize;
            gl.glBufferData(gl::ELEMENT_ARRAY_BUFFER, size, order.as_ptr().cast(), gl::STATIC_DRAW);
        }
        for (index, (size, start)) in [(3, 0usize), (3, 12), (2, 24)].into_iter().enumerate() {
            gl.glEnableVertexAttribArray(index as u32);
            gl.glVertexAttribPointer(index as u32, size, gl::FLOAT, 0, stride as c_int, start as *const c_void);
        }
        gl.glBindVertexArray(0);
    }
    (array, buffers)
}

fn picture(gl: &Gl, picture: &Picture) -> u32 {
    let mut texture = 0;
    let (w, h) = (picture.width as c_int, picture.height as c_int);
    // A short one would be read past its end.
    let mut rgba = picture.rgba.clone();
    rgba.resize(w as usize * h as usize * 4, 255);
    // SAFETY: `rgba` has just been made as long as the size says.
    unsafe {
        gl.glGenTextures(1, &mut texture);
        gl.glActiveTexture(gl::TEXTURE0);
        gl.glBindTexture(gl::TEXTURE_2D, texture);
        let (inner, data) = (gl::SRGB8_ALPHA8 as c_int, rgba.as_ptr().cast());
        gl.glTexImage2D(gl::TEXTURE_2D, 0, inner, w, h, 0, gl::RGBA, gl::UNSIGNED_BYTE, data);
        gl.glGenerateMipmap(gl::TEXTURE_2D);
        gl.glTexParameteri(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::LINEAR_MIPMAP_LINEAR as c_int);
        for side in [gl::TEXTURE_WRAP_S, gl::TEXTURE_WRAP_T] {
            gl.glTexParameteri(gl::TEXTURE_2D, side, gl::CLAMP_TO_EDGE as c_int);
        }
    }
    texture
}

/// The framebuffer and its texture.
fn shadow_map(gl: &Gl) -> (u32, u32) {
    let (mut framebuffer, mut texture) = (0, 0);
    let side = look::SHADOWS;
    // SAFETY: no data is handed over, so OpenGL only sets the memory aside.
    unsafe {
        gl.glGenTextures(1, &mut texture);
        gl.glBindTexture(gl::TEXTURE_2D, texture);
        let (inner, kind) = (gl::DEPTH_COMPONENT24 as c_int, gl::UNSIGNED_INT);
        gl.glTexImage2D(gl::TEXTURE_2D, 0, inner, side, side, 0, gl::DEPTH_COMPONENT, kind, null());
        for (what, value) in [
            (gl::TEXTURE_MIN_FILTER, gl::LINEAR),
            (gl::TEXTURE_MAG_FILTER, gl::LINEAR),
            (gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE),
            (gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE),
            (gl::TEXTURE_COMPARE_MODE, gl::COMPARE_REF_TO_TEXTURE),
            (gl::TEXTURE_COMPARE_FUNC, gl::LEQUAL),
        ] {
            gl.glTexParameteri(gl::TEXTURE_2D, what, value as c_int);
        }
        gl.glGenFramebuffers(1, &mut framebuffer);
        gl.glBindFramebuffer(gl::FRAMEBUFFER, framebuffer);
        gl.glFramebufferTexture2D(gl::FRAMEBUFFER, gl::DEPTH_ATTACHMENT, gl::TEXTURE_2D, texture, 0);
        gl.glDrawBuffers(1, &0);
        gl.glReadBuffer(0);
    }
    (framebuffer, texture)
}

impl Canvas {
    fn new(gl: &Gl, size: (c_int, c_int), samples: c_int) -> Result<Canvas, String> {
        let mut made = Canvas { size, ..Canvas::default() };
        // SAFETY: the names are written to places of their own.
        let complete = unsafe {
            gl.glGenFramebuffers(1, &mut made.framebuffer);
            gl.glBindFramebuffer(gl::FRAMEBUFFER, made.framebuffer);
            for (name, format, spot) in [
                (&mut made.colour, gl::RGBA8, gl::COLOR_ATTACHMENT0),
                (&mut made.depth, gl::DEPTH_COMPONENT24, gl::DEPTH_ATTACHMENT),
            ] {
                gl.glGenRenderbuffers(1, name);
                gl.glBindRenderbuffer(gl::RENDERBUFFER, *name);
                gl.glRenderbufferStorageMultisample(gl::RENDERBUFFER, samples, format, size.0, size.1);
                gl.glFramebufferRenderbuffer(gl::FRAMEBUFFER, spot, gl::RENDERBUFFER, *name);
            }
            gl.glCheckFramebufferStatus(gl::FRAMEBUFFER) == gl::FRAMEBUFFER_COMPLETE
        };
        if complete {
            return Ok(made);
        }
        made.delete(gl);
        Err(format!("no canvas of {}x{}", size.0, size.1))
    }

    /// OpenGL skips a name of 0, which is what one that was never made has.
    fn delete(&self, gl: &Gl) {
        // SAFETY: one name each, and they are not used again.
        unsafe {
            gl.glDeleteFramebuffers(1, &self.framebuffer);
            gl.glDeleteRenderbuffers(1, &self.colour);
            gl.glDeleteRenderbuffers(1, &self.depth);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character::model;

    /// Needs a display and a real avatar, which must never be in the repository:
    /// `CORDIAL_TEST_AVATAR` is a folder with `avatar.obj`, `avatar.mtl` and the
    /// textures, `CORDIAL_TEST_SHOTS` where the pictures go to be looked at. They
    /// are raw RGBA, premultiplied, 1024x754: a PNG would not keep the numbers.
    #[test]
    #[ignore = "needs a display and a real avatar"]
    fn it_draws_the_entrance_and_the_loop() {
        const PAGE: [f64; 4] = [0.0, 0.0, 1024.0, 754.0];
        const SIZE: (c_int, c_int) = (1024, 754);
        let from = std::path::PathBuf::from(std::env::var_os("CORDIAL_TEST_AVATAR").unwrap());
        let shots = std::path::PathBuf::from(std::env::var_os("CORDIAL_TEST_SHOTS").unwrap());
        let file = |name: &str| std::fs::read(from.join(name)).unwrap();
        let textures = std::fs::read_dir(&from)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.starts_with("avatar.") && !name.ends_with(".json"))
            .map(|name| (name.clone(), file(&name)))
            .collect();
        let avatar = model::read(&model::Files { obj: file("avatar.obj"), mtl: file("avatar.mtl"), textures }).unwrap();
        libadwaita::gtk::init().unwrap();

        // The shaders have to be right for both kinds of OpenGL.
        for (kind, api) in [("gl", gdk::GLAPI::GL), ("es", gdk::GLAPI::GLES)] {
            let context = gdk::Display::default().unwrap().create_gl_context().unwrap();
            context.set_allowed_apis(api);
            context.realize().unwrap();
            println!("{kind} {:?}: {}", context.version(), driver(&context).unwrap());
            let started = std::time::Instant::now();
            let mut renderer = Renderer::new(&context, &avatar, Brand::Cordial).unwrap();
            renderer.finish();
            println!("  loaded in {:?}", started.elapsed());

            let mut shoot = |name: &str, t: f64, size: (c_int, c_int)| {
                let onto = Canvas::new(&renderer.gl, size, 0).unwrap();
                let mut rows = vec![0u8; (size.0 * size.1 * 4) as usize];
                // SAFETY: `onto` was just made in this context, and rows of whole
                // pixels need no padding, so this is what `rows` holds.
                unsafe {
                    renderer.gl.glBindFramebuffer(gl::FRAMEBUFFER, onto.framebuffer);
                    renderer.draw(t, PAGE, size).unwrap();
                    let out = rows.as_mut_ptr().cast();
                    renderer.gl.glReadPixels(0, 0, size.0, size.1, gl::RGBA, gl::UNSIGNED_BYTE, out);
                }
                onto.delete(&renderer.gl);
                // OpenGL's rows start at the bottom.
                let rows: Vec<u8> = rows.chunks(size.0 as usize * 4).rev().flatten().copied().collect();
                std::fs::write(shots.join(format!("{kind}-{name}.rgba")), rows).unwrap();
            };
            for t in [0.0, 1.0, 2.2, 2.6, 3.0, 5.0, 19.0] {
                shoot(&format!("{t:.1}"), t, SIZE);
            }
            shoot("double", 19.0, (SIZE.0 * 2, SIZE.1 * 2));

            for (name, size, from) in
                [("entrance", SIZE, 1.9), ("loop", SIZE, 5.0), ("loop at double size", (SIZE.0 * 2, SIZE.1 * 2), 5.0)]
            {
                let onto = Canvas::new(&renderer.gl, size, 0).unwrap();
                // SAFETY: `onto` was just made in this context.
                unsafe { renderer.gl.glBindFramebuffer(gl::FRAMEBUFFER, onto.framebuffer) };
                let mut took: Vec<f64> = (0..52)
                    .map(|n| {
                        let started = std::time::Instant::now();
                        renderer.draw(from + f64::from(n) / 60.0, PAGE, size).unwrap();
                        renderer.finish();
                        started.elapsed().as_secs_f64() * 1e3
                    })
                    .skip(2)
                    .collect();
                onto.delete(&renderer.gl);
                took.sort_by(f64::total_cmp);
                println!("  {name}: {:.2} ms a frame, the slowest {:.2}", took[took.len() / 2], took[took.len() - 1]);
            }
            renderer.delete();
            gdk::GLContext::clear_current();
        }
    }
}
