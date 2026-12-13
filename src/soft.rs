//! The window: winit for the window and input, egui for the interface, and the CPU
//! renderer in raster.rs presenting through softbuffer (a plain GDI bitmap). It paints
//! only when egui asks: on input, on a message from the network/audio side, or at the
//! delay the interface requested (once a second while a song plays).
use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant};

use egui::{ViewportBuilder, ViewportId, ViewportInfo};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

use crate::app::App;
use crate::raster::Raster;

/// Animations (spinner, hover fades) never paint faster than this.
/// Animations and scrolling paint at most once per screen refresh (set from the monitor
/// the window opens on; 60 Hz until then).
static FRAME_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(16_667);

#[allow(non_snake_case)]
fn MIN_FRAME() -> Duration {
    Duration::from_micros(FRAME_US.load(std::sync::atomic::Ordering::Relaxed))
}

pub struct Wake(Duration);

struct Win {
    window: Rc<Window>,
    state: egui_winit::State,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    raster: Raster,
    info: ViewportInfo,
}

struct Shell {
    app: App,
    ctx: egui::Context,
    viewport: ViewportBuilder,
    win: Option<Win>,
    next_paint: Option<Instant>,
    last_paint: Instant,
    /// the launch picture, over the app until it has collapsed
    splash: Option<crate::splash::Splash>,
}

/// The repaint hook for other threads.
pub fn waker(proxy: EventLoopProxy<Wake>) -> impl Fn(egui::RequestRepaintInfo) + Send + Sync + 'static {
    move |info| {
        let _ = proxy.send_event(Wake(info.delay));
    }
}

pub fn event_loop() -> EventLoop<Wake> {
    EventLoop::<Wake>::with_user_event().build().expect("event loop")
}

pub fn run(el: EventLoop<Wake>, ctx: egui::Context, app: App, viewport: ViewportBuilder, splash: Option<crate::splash::Splash>) {
    let mut shell = Shell { app, ctx, viewport, win: None, next_paint: None, last_paint: Instant::now(), splash };
    let _ = el.run_app(&mut shell);
}

impl Shell {
    fn schedule(&mut self, at: Instant) {
        self.next_paint = Some(self.next_paint.map_or(at, |t| t.min(at)));
    }

    fn paint(&mut self, el: &ActiveEventLoop) {
        let Some(w) = &mut self.win else { return };
        self.last_paint = Instant::now();
        let t0 = self.last_paint;
        let mut raw = w.state.take_egui_input(&w.window);
        egui_winit::update_viewport_info(&mut w.info, &self.ctx, &w.window, false);
        raw.viewports.insert(ViewportId::ROOT, w.info.clone());
        // test runs: clicks from a file (selftest::injected), checked ~20 times a second
        let injecting = match crate::selftest::injected(self.ctx.pixels_per_point()) {
            Some(ev) => {
                raw.events.extend(ev);
                true
            }
            None => false,
        };
        // minimized: the app still runs (songs go on), but nothing is drawn
        let hidden = w.window.is_minimized().unwrap_or(false);
        self.app.hidden = hidden;
        crate::selftest::causes(&self.ctx.repaint_causes());
        let (app, splash) = (&mut self.app, &mut self.splash);
        let out = self.ctx.run_ui(raw, |ui| {
            app.ui(ui);
            if splash.as_mut().is_some_and(|s| !s.paint(ui.ctx())) {
                *splash = None;
            }
        });
        if injecting {
            self.ctx.request_repaint_after(Duration::from_millis(50));
        }
        w.state.handle_platform_output_with_event_loop(&w.window, el, out.platform_output);
        let mut delay = Duration::MAX;
        if let Some(vo) = out.viewport_output.get(&ViewportId::ROOT) {
            let mut actions = Vec::new();
            egui_winit::process_viewport_commands(&self.ctx, &mut w.info, vo.commands.iter().cloned(), &w.window, &mut actions);
            delay = vo.repaint_delay;
        }
        let ppp = out.pixels_per_point;
        let t_ui = t0.elapsed().as_secs_f32() * 1000.0;
        let prims = if hidden { Vec::new() } else { self.ctx.tessellate(out.shapes, ppp) };
        let t_tess = t0.elapsed().as_secs_f32() * 1000.0 - t_ui;
        let size = w.window.inner_size();
        let (pw, ph) = (size.width as usize, size.height as usize);
        let surface = &mut w.surface;
        w.raster.paint(pw, ph, ppp, &out.textures_delta, &prims, |draw| {
            let (Some(nw), Some(nh)) = (NonZeroU32::new(pw as u32), NonZeroU32::new(ph as u32)) else { return };
            if surface.resize(nw, nh).is_err() {
                return;
            }
            let Ok(mut buf) = surface.buffer_mut() else { return };
            let kept = buf.age() == 1;
            let rects = draw(&mut buf, kept);
            let damage: Vec<softbuffer::Rect> = rects
                .iter()
                .filter_map(|r| {
                    Some(softbuffer::Rect {
                        x: r[0] as u32,
                        y: r[1] as u32,
                        width: NonZeroU32::new(r[2] as u32)?,
                        height: NonZeroU32::new(r[3] as u32)?,
                    })
                })
                .collect();
            let _ = if kept { buf.present_with_damage(&damage) } else { buf.present() };
        });
        crate::selftest::painted(t0.elapsed().as_secs_f32() * 1000.0, t_ui, t_tess);
        if self.app.wants_close() {
            self.app.on_exit();
            el.exit();
            return;
        }
        if delay != Duration::MAX {
            let at = Instant::now() + delay.max(if delay.is_zero() { MIN_FRAME() } else { Duration::ZERO });
            self.next_paint = None;
            self.schedule(at);
        } else {
            self.next_paint = None;
        }
    }
}

impl ApplicationHandler<Wake> for Shell {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.win.is_some() {
            return;
        }
        let attrs = egui_winit::create_winit_window_attributes(&self.ctx, self.viewport.clone());
        let window = Rc::new(el.create_window(attrs).expect("a window"));
        if let Some(mhz) = window.current_monitor().and_then(|m| m.refresh_rate_millihertz()).filter(|m| *m >= 30_000) {
            let us = (1_000_000_000u64 / mhz as u64).clamp(4_000, 16_667);
            FRAME_US.store(us, std::sync::atomic::Ordering::Relaxed);
        }
        egui_winit::apply_viewport_builder_to_window(&self.ctx, &window, &self.viewport);
        let context = softbuffer::Context::new(window.clone()).expect("softbuffer");
        let surface = softbuffer::Surface::new(&context, window.clone()).expect("softbuffer surface");
        let state = egui_winit::State::new(
            self.ctx.clone(),
            ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(8192),
        );
        let mut info = ViewportInfo::default();
        egui_winit::update_viewport_info(&mut info, &self.ctx, &window, true);
        if let Ok(h) = window.window_handle()
            && let RawWindowHandle::Win32(h) = h.as_raw() {
                self.app.attach_window(h.hwnd.get());
            }
        window.request_redraw();
        self.win = Some(Win { window, state, surface, raster: Raster::default(), info });
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(w) = &mut self.win else { return };
        match &event {
            WindowEvent::CloseRequested => {
                self.app.on_exit();
                el.exit();
                return;
            }
            WindowEvent::RedrawRequested => {
                self.paint(el);
                return;
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => w.window.request_redraw(),
            // a listen-together link copied in another app: offer to join
            WindowEvent::Focused(true) => self.app.clipboard_seen(w.state.clipboard_text()),
            _ => {}
        }
        let r = w.state.on_window_event(&w.window, &event);
        if r.repaint {
            // input: paint soon, but not faster than MIN_FRAME
            let at = (self.last_paint + MIN_FRAME()).max(Instant::now());
            self.schedule(at);
        }
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, wake: Wake) {
        let at = Instant::now() + wake.0.min(Duration::from_secs(3600));
        self.schedule(at.max(self.last_paint + MIN_FRAME()));
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        match self.next_paint {
            Some(t) if t <= Instant::now() => {
                self.next_paint = None;
                // A minimized HWND can defer WM_PAINT until it is restored.
                // Keep media commands, the sleep timer and checkpoints on time.
                if self.win.as_ref().is_some_and(|w| w.window.is_minimized() == Some(true)) {
                    self.paint(el);
                    el.set_control_flow(self.next_paint.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
                } else {
                    if let Some(w) = &self.win {
                        w.window.request_redraw();
                    }
                    el.set_control_flow(ControlFlow::Wait);
                }
            }
            Some(t) => el.set_control_flow(ControlFlow::WaitUntil(t)),
            None => el.set_control_flow(ControlFlow::Wait),
        }
    }
}
