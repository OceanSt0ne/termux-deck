//! SDL2 window + OpenGL ES backend for the imgui frontend.
//!
//! SDL2 picks Wayland or X11 itself. We request an OpenGL ES 2.0 context so
//! the same code works on Mesa KGSL / Turnip and through Xwayland.

use std::time::Duration;

use glow::HasContext;
use imgui::{ConfigFlags, Context};
use imgui_sdl2_support::SdlPlatform;
use sdl2::event::{Event, WindowEvent};
use sdl2::video::{GLProfile, SwapInterval};
use tdeck_core::DeckPaths;

use crate::{ui, GuiError, GuiState, Result};

pub fn run(paths: DeckPaths) -> Result<()> {
    let mut state = GuiState::new(paths)?;

    let sdl = sdl2::init().map_err(GuiError::Backend)?;
    let video = sdl.video().map_err(GuiError::Backend)?;
    {
        let attr = video.gl_attr();
        attr.set_context_profile(GLProfile::GLES);
        attr.set_context_version(2, 0);
        attr.set_double_buffer(true);
    }

    let window = video
        .window("TermuxDeck", 1280, 720)
        .position_centered()
        .resizable()
        .opengl()
        .build()
        .map_err(|e| GuiError::Backend(e.to_string()))?;
    let gl_context = window
        .gl_create_context()
        .map_err(GuiError::Backend)?;
    window
        .gl_make_current(&gl_context)
        .map_err(GuiError::Backend)?;
    let _ = video.gl_set_swap_interval(SwapInterval::VSync);

    // Safety: the GL context is current on this thread for the whole loop and
    // the loader closure stays valid as long as `video` (and thus SDL) lives.
    let gl = unsafe {
        glow::Context::from_loader_function(|name| {
            video.gl_get_proc_address(name) as *const _
        })
    };

    let mut imgui = Context::create();
    imgui.set_ini_filename(None::<std::path::PathBuf>);
    imgui
        .io_mut()
        .config_flags
        .insert(ConfigFlags::NAV_ENABLE_KEYBOARD);
    crate::theme::apply(&mut imgui);

    let mut platform = SdlPlatform::new(&mut imgui);
    let mut renderer =
        imgui_glow_renderer::AutoRenderer::new(gl, &mut imgui)
            .map_err(|e| GuiError::Imgui(e.to_string()))?;
    let mut event_pump = sdl.event_pump().map_err(GuiError::Backend)?;

    loop {
        let mut quit = false;
        for event in event_pump.poll_iter() {
            match &event {
                Event::Quit { .. } => quit = true,
                Event::Window {
                    win_event: WindowEvent::Close,
                    ..
                } => quit = true,
                _ => {}
            }
            platform.handle_event(&mut imgui, &event);
        }
        if quit {
            break;
        }

        state.poll_launch();

        platform.prepare_frame(&mut imgui, &window, &event_pump);
        {
            let ui = imgui.frame();
            ui::draw(ui, &mut state);
        }
        let draw_data = imgui.render();

        let (width, height) = window.drawable_size();
        let gl = renderer.gl_context();
        unsafe {
            gl.viewport(0, 0, width as i32, height as i32);
            let [r, g, b, a] = crate::theme::BG;
            gl.clear_color(r, g, b, a);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
        renderer
            .render(draw_data)
            .map_err(|e| GuiError::Imgui(e.to_string()))?;
        window.gl_swap_window();

        std::thread::sleep(Duration::from_millis(10));
    }

    drop(gl_context);
    Ok(())
}
