use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

use libloading::Library;

type Handle = *mut c_void;
type Init = unsafe extern "C" fn(u32) -> c_int;
type Quit = unsafe extern "C" fn();
type GetError = unsafe extern "C" fn() -> *const c_char;
type SetAttribute = unsafe extern "C" fn(c_int, c_int) -> c_int;
type CreateWindow = unsafe extern "C" fn(*const c_char, c_int, c_int, c_int, c_int, u32) -> Handle;
type Destroy = unsafe extern "C" fn(Handle);
type CreateContext = unsafe extern "C" fn(Handle) -> Handle;
type MakeCurrent = unsafe extern "C" fn(Handle, Handle) -> c_int;
type GetProcAddress = unsafe extern "C" fn(*const c_char) -> *const c_void;
type PollEvent = unsafe extern "C" fn(Handle) -> c_int;
type KeyboardState = unsafe extern "C" fn(*mut c_int) -> *const u8;
type SetTitle = unsafe extern "C" fn(Handle, *const c_char);
type CreateRenderer = unsafe extern "C" fn(Handle, c_int, u32) -> Handle;
type CreateTexture = unsafe extern "C" fn(Handle, u32, c_int, c_int, c_int) -> Handle;
type UpdateTexture = unsafe extern "C" fn(Handle, *const c_void, *const c_void, c_int) -> c_int;
type RenderCopyEx = unsafe extern "C" fn(
    Handle,
    Handle,
    *const c_void,
    *const c_void,
    f64,
    *const c_void,
    c_int,
) -> c_int;
type RenderPresent = unsafe extern "C" fn(Handle);

pub struct Sdl {
    _library: Library,
    quit: Quit,
    error: GetError,
    destroy_window: Destroy,
    delete_context: Destroy,
    destroy_renderer: Destroy,
    destroy_texture: Destroy,
    get_proc: GetProcAddress,
    update_texture: UpdateTexture,
    render_copy_ex: RenderCopyEx,
    render_present: RenderPresent,
    poll_event: PollEvent,
    keyboard_state: KeyboardState,
    set_title: SetTitle,
    gl_window: Handle,
    window: Handle,
    context: Handle,
    renderer: Handle,
    texture: Handle,
}

impl Sdl {
    pub fn new(hidden: bool) -> Result<Self, String> {
        unsafe {
            let library = Library::new("libSDL2-2.0.so.0").map_err(|e| e.to_string())?;
            macro_rules! symbol {
                ($name:literal, $kind:ty) => {
                    *library
                        .get::<$kind>(concat!($name, "\0").as_bytes())
                        .map_err(|e| e.to_string())?
                };
            }
            let init = symbol!("SDL_Init", Init);
            let quit = symbol!("SDL_Quit", Quit);
            let error = symbol!("SDL_GetError", GetError);
            let set_attribute = symbol!("SDL_GL_SetAttribute", SetAttribute);
            let create_window = symbol!("SDL_CreateWindow", CreateWindow);
            let destroy_window = symbol!("SDL_DestroyWindow", Destroy);
            let create_context = symbol!("SDL_GL_CreateContext", CreateContext);
            let make_current = symbol!("SDL_GL_MakeCurrent", MakeCurrent);
            let delete_context = symbol!("SDL_GL_DeleteContext", Destroy);
            let get_proc = symbol!("SDL_GL_GetProcAddress", GetProcAddress);
            let create_renderer = symbol!("SDL_CreateRenderer", CreateRenderer);
            let destroy_renderer = symbol!("SDL_DestroyRenderer", Destroy);
            let create_texture = symbol!("SDL_CreateTexture", CreateTexture);
            let destroy_texture = symbol!("SDL_DestroyTexture", Destroy);
            let update_texture = symbol!("SDL_UpdateTexture", UpdateTexture);
            let render_copy_ex = symbol!("SDL_RenderCopyEx", RenderCopyEx);
            let render_present = symbol!("SDL_RenderPresent", RenderPresent);
            let poll_event = symbol!("SDL_PollEvent", PollEvent);
            let keyboard_state = symbol!("SDL_GetKeyboardState", KeyboardState);
            let set_title = symbol!("SDL_SetWindowTitle", SetTitle);
            if init(0x20) != 0 {
                return Err(CStr::from_ptr(error()).to_string_lossy().into_owned());
            }
            let mut sdl = Self {
                _library: library,
                quit,
                error,
                destroy_window,
                delete_context,
                destroy_renderer,
                destroy_texture,
                get_proc,
                update_texture,
                render_copy_ex,
                render_present,
                poll_event,
                keyboard_state,
                set_title,
                gl_window: ptr::null_mut(),
                window: ptr::null_mut(),
                context: ptr::null_mut(),
                renderer: ptr::null_mut(),
                texture: ptr::null_mut(),
            };
            for (attribute, value) in [(17, 4), (18, 3), (21, 1), (5, 1)] {
                if set_attribute(attribute, value) != 0 {
                    return Err(sdl.last_error("SDL_GL_SetAttribute"));
                }
            }
            let title = c"N64 edge experiment";
            let centered = 0x2fff0000;
            sdl.gl_window = create_window(title.as_ptr(), centered, centered, 640, 480, 0x2 | 0x8);
            if sdl.gl_window.is_null() {
                return Err(sdl.last_error("SDL_CreateWindow (OpenGL)"));
            }
            sdl.context = create_context(sdl.gl_window);
            if sdl.context.is_null() {
                return Err(sdl.last_error("SDL_GL_CreateContext"));
            }
            if !hidden {
                sdl.window = create_window(title.as_ptr(), centered, centered, 640, 480, 0x4);
                if sdl.window.is_null() {
                    return Err(sdl.last_error("SDL_CreateWindow (display)"));
                }
                sdl.renderer = create_renderer(sdl.window, -1, 1);
                if sdl.renderer.is_null() {
                    return Err(sdl.last_error("SDL_CreateRenderer (software)"));
                }
                // RGBA byte order on little-endian hosts; streaming texture.
                sdl.texture = create_texture(sdl.renderer, 0x16762004, 1, 640, 480);
                if sdl.texture.is_null() {
                    return Err(sdl.last_error("SDL_CreateTexture"));
                }
            }
            if make_current(sdl.gl_window, sdl.context) != 0 {
                return Err(sdl.last_error("SDL_GL_MakeCurrent"));
            }
            Ok(sdl)
        }
    }

    fn last_error(&self, operation: &str) -> String {
        unsafe {
            format!(
                "{operation}: {}",
                CStr::from_ptr((self.error)()).to_string_lossy()
            )
        }
    }

    pub fn gl_proc(&self, name: &str) -> *const c_void {
        let name = CString::new(name).expect("OpenGL symbol has no NUL");
        unsafe { (self.get_proc)(name.as_ptr()) }
    }

    pub fn present(&self, pixels: &[u8]) -> Result<(), String> {
        if self.renderer.is_null() || pixels.len() != 640 * 480 * 4 {
            return Err("invalid software presentation".into());
        }
        unsafe {
            if (self.update_texture)(self.texture, ptr::null(), pixels.as_ptr().cast(), 640 * 4)
                != 0
            {
                return Err(self.last_error("SDL_UpdateTexture"));
            }
            if (self.render_copy_ex)(
                self.renderer,
                self.texture,
                ptr::null(),
                ptr::null(),
                0.0,
                ptr::null(),
                2,
            ) != 0
            {
                return Err(self.last_error("SDL_RenderCopyEx"));
            }
            (self.render_present)(self.renderer);
        }
        Ok(())
    }

    pub fn title(&self, title: &str) -> Result<(), String> {
        if !self.window.is_null() {
            let title = CString::new(title).map_err(|e| e.to_string())?;
            unsafe { (self.set_title)(self.window, title.as_ptr()) };
        }
        Ok(())
    }

    pub fn should_close(&self) -> bool {
        // SDL2's event union occupies 56 bytes and requires pointer alignment.
        let mut event = [0u64; 7];
        unsafe {
            while (self.poll_event)(event.as_mut_ptr().cast()) != 0 {
                let kind = event[0] as u32;
                let window_event = *((event.as_ptr() as *const u8).add(12));
                if kind == 0x100 || (kind == 0x200 && window_event == 14) {
                    return true;
                }
            }
            let mut count = 0;
            let keys = (self.keyboard_state)(&mut count);
            !keys.is_null() && count > 41 && *keys.add(41) != 0
        }
    }
}

impl Drop for Sdl {
    fn drop(&mut self) {
        unsafe {
            if !self.texture.is_null() {
                (self.destroy_texture)(self.texture);
            }
            if !self.renderer.is_null() {
                (self.destroy_renderer)(self.renderer);
            }
            if !self.context.is_null() {
                (self.delete_context)(self.context);
            }
            if !self.window.is_null() {
                (self.destroy_window)(self.window);
            }
            if !self.gl_window.is_null() {
                (self.destroy_window)(self.gl_window);
            }
            (self.quit)();
        }
    }
}
