//! The OpenGL functions the renderer calls, out of the libepoxy GTK brought.
//!
//! GTK links libepoxy and draws with it, so the functions are in the process
//! already. Looking them up there needs no crate and no library at build time,
//! and leaves the choice between OpenGL ES and desktop OpenGL where GTK made it.

// The names and the arguments are OpenGL's.
#![allow(non_snake_case, clippy::too_many_arguments)]

use std::ffi::{c_char, c_int, c_void};

pub type Enum = u32;

macro_rules! functions {
    ($($(#[$when:meta])* $name:ident($($arg:ident: $kind:ty),*) $(-> $out:ty)?;)*) => {
        /// Where libepoxy keeps each function, and not the function: the address
        /// there is a stub that finds the driver's own on the first call.
        pub struct Gl { $($(#[$when])* $name: *const unsafe extern "C" fn($($kind),*) $(-> $out)?),* }

        impl Gl {
            /// `None` when GTK did not bring a libepoxy, and then nothing is drawn.
            pub fn load() -> Option<Gl> {
                $(
                    $(#[$when])*
                    let $name = {
                        let name = concat!("epoxy_", stringify!($name), "\0");
                        // SAFETY: the name ends in a NUL, and `dlsym` only reads it.
                        let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr().cast()) };
                        if found.is_null() {
                            return None;
                        }
                        found
                    };
                )*
                Some(Gl { $($(#[$when])* $name: $name.cast()),* })
            }

            $(
                $(#[$when])*
                /// # Safety
                /// As OpenGL has it, with a context of version 3.3 or ES 3.0 current:
                /// libepoxy ends the process over a function the context lacks.
                pub unsafe fn $name(&self, $($arg: $kind),*) $(-> $out)? {
                    // SAFETY: `load` found the variable, libepoxy never unloads
                    // and never leaves it empty. The rest is the caller's.
                    unsafe { (*self.$name)($($arg),*) }
                }
            )*
        }
    };
}

functions! {
    glActiveTexture(unit: Enum);
    glAttachShader(program: u32, shader: u32);
    glBindBuffer(target: Enum, buffer: u32);
    glBindFramebuffer(target: Enum, framebuffer: u32);
    glBindRenderbuffer(target: Enum, renderbuffer: u32);
    glBindTexture(target: Enum, texture: u32);
    glBindVertexArray(array: u32);
    glBlitFramebuffer(x0: c_int, y0: c_int, x1: c_int, y1: c_int, u0: c_int, v0: c_int, u1: c_int, v1: c_int, mask: u32, filter: Enum);
    glBufferData(target: Enum, size: isize, data: *const c_void, usage: Enum);
    glCheckFramebufferStatus(target: Enum) -> Enum;
    glClear(mask: u32);
    glClearColor(r: f32, g: f32, b: f32, a: f32);
    glCompileShader(shader: u32);
    glCreateProgram() -> u32;
    glCreateShader(kind: Enum) -> u32;
    glDeleteBuffers(n: c_int, buffers: *const u32);
    glDeleteFramebuffers(n: c_int, framebuffers: *const u32);
    glDeleteProgram(program: u32);
    glDeleteRenderbuffers(n: c_int, renderbuffers: *const u32);
    glDeleteShader(shader: u32);
    glDeleteTextures(n: c_int, textures: *const u32);
    glDeleteVertexArrays(n: c_int, arrays: *const u32);
    glDisable(what: Enum);
    glDrawArrays(mode: Enum, first: c_int, count: c_int);
    glDrawElements(mode: Enum, count: c_int, kind: Enum, first: *const c_void);
    glDrawBuffers(n: c_int, buffers: *const Enum);
    glEnable(what: Enum);
    glEnableVertexAttribArray(index: u32);
    glFinish();
    glFramebufferRenderbuffer(target: Enum, at: Enum, kind: Enum, renderbuffer: u32);
    glFramebufferTexture2D(target: Enum, at: Enum, kind: Enum, texture: u32, level: c_int);
    glGenBuffers(n: c_int, buffers: *mut u32);
    glGenFramebuffers(n: c_int, framebuffers: *mut u32);
    glGenRenderbuffers(n: c_int, renderbuffers: *mut u32);
    glGenTextures(n: c_int, textures: *mut u32);
    glGenVertexArrays(n: c_int, arrays: *mut u32);
    glGenerateMipmap(target: Enum);
    glGetError() -> Enum;
    glGetIntegerv(what: Enum, out: *mut c_int);
    glGetProgramiv(program: u32, what: Enum, out: *mut c_int);
    glGetShaderInfoLog(shader: u32, most: c_int, length: *mut c_int, log: *mut c_char);
    glGetShaderiv(shader: u32, what: Enum, out: *mut c_int);
    glGetString(what: Enum) -> *const u8;
    glGetUniformLocation(program: u32, name: *const c_char) -> c_int;
    glLinkProgram(program: u32);
    glMinSampleShading(share: f32);
    glReadBuffer(from: Enum);
    #[cfg(test)]
    glReadPixels(x: c_int, y: c_int, w: c_int, h: c_int, format: Enum, kind: Enum, out: *mut c_void);
    glRenderbufferStorageMultisample(target: Enum, samples: c_int, format: Enum, w: c_int, h: c_int);
    glShaderSource(shader: u32, n: c_int, text: *const *const c_char, lengths: *const c_int);
    glTexImage2D(target: Enum, level: c_int, inner: c_int, w: c_int, h: c_int, border: c_int, format: Enum, kind: Enum, data: *const c_void);
    glTexParameteri(target: Enum, what: Enum, value: c_int);
    glUniform1f(at: c_int, value: f32);
    glUniform1i(at: c_int, value: c_int);
    glUniform2f(at: c_int, x: f32, y: f32);
    glUniform3f(at: c_int, x: f32, y: f32, z: f32);
    glUniform3fv(at: c_int, n: c_int, value: *const f32);
    glUniform4fv(at: c_int, n: c_int, value: *const f32);
    glUniformMatrix4fv(at: c_int, n: c_int, rows: u8, value: *const f32);
    glUseProgram(program: u32);
    glVertexAttribPointer(index: u32, size: c_int, kind: Enum, normalised: u8, stride: c_int, start: *const c_void);
    glViewport(x: c_int, y: c_int, w: c_int, h: c_int);
}

pub const TRIANGLES: Enum = 0x0004;
pub const TRIANGLE_STRIP: Enum = 0x0005;
pub const DEPTH_BUFFER_BIT: u32 = 0x0100;
pub const COLOR_BUFFER_BIT: u32 = 0x4000;
pub const LEQUAL: Enum = 0x0203;
pub const DEPTH_TEST: Enum = 0x0B71;
pub const TEXTURE_2D: Enum = 0x0DE1;
pub const UNSIGNED_BYTE: Enum = 0x1401;
pub const UNSIGNED_SHORT: Enum = 0x1403;
pub const UNSIGNED_INT: Enum = 0x1405;
pub const FLOAT: Enum = 0x1406;
pub const DEPTH_COMPONENT: Enum = 0x1902;
pub const RGBA: Enum = 0x1908;
pub const RENDERER: Enum = 0x1F01;
pub const NEAREST: Enum = 0x2600;
pub const LINEAR: Enum = 0x2601;
pub const LINEAR_MIPMAP_LINEAR: Enum = 0x2703;
pub const TEXTURE_MAG_FILTER: Enum = 0x2800;
pub const TEXTURE_MIN_FILTER: Enum = 0x2801;
pub const TEXTURE_WRAP_S: Enum = 0x2802;
pub const TEXTURE_WRAP_T: Enum = 0x2803;
pub const RGBA8: Enum = 0x8058;
pub const CLAMP_TO_EDGE: Enum = 0x812F;
pub const DEPTH_COMPONENT24: Enum = 0x81A6;
pub const TEXTURE0: Enum = 0x84C0;
pub const TEXTURE1: Enum = 0x84C1;
pub const TEXTURE_MAX_ANISOTROPY: Enum = 0x84FE;
pub const MAX_TEXTURE_MAX_ANISOTROPY: Enum = 0x84FF;
pub const TEXTURE_COMPARE_MODE: Enum = 0x884C;
pub const TEXTURE_COMPARE_FUNC: Enum = 0x884D;
pub const COMPARE_REF_TO_TEXTURE: Enum = 0x884E;
pub const ARRAY_BUFFER: Enum = 0x8892;
pub const ELEMENT_ARRAY_BUFFER: Enum = 0x8893;
pub const STATIC_DRAW: Enum = 0x88E4;
pub const FRAGMENT_SHADER: Enum = 0x8B30;
pub const VERTEX_SHADER: Enum = 0x8B31;
pub const COMPILE_STATUS: Enum = 0x8B81;
pub const LINK_STATUS: Enum = 0x8B82;
pub const SAMPLE_SHADING: Enum = 0x8C36;
pub const SRGB8_ALPHA8: Enum = 0x8C43;
pub const DRAW_FRAMEBUFFER_BINDING: Enum = 0x8CA6;
pub const READ_FRAMEBUFFER: Enum = 0x8CA8;
pub const DRAW_FRAMEBUFFER: Enum = 0x8CA9;
pub const FRAMEBUFFER_COMPLETE: Enum = 0x8CD5;
pub const COLOR_ATTACHMENT0: Enum = 0x8CE0;
pub const DEPTH_ATTACHMENT: Enum = 0x8D00;
pub const FRAMEBUFFER: Enum = 0x8D40;
pub const RENDERBUFFER: Enum = 0x8D41;
