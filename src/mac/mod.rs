//! The window on Macs with Apple chips.
//!
//! Elsewhere `eframe` runs the window. On a Mac its window alone needs 90 MB or
//! more, because macOS keeps up to five copies of the picture for it. This does
//! the same job for our one window and keeps two copies at most, see `screen`.

mod memory;
mod painter;
mod screen;

use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui::ahash::HashSet;
use eframe::egui::{
    self, ViewportBuilder, ViewportCommand, ViewportEvent, ViewportId, ViewportInfo,
};
use egui_winit::accesskit_winit;
use egui_winit::ActionRequested;
use objc2::rc::{autoreleasepool, Allocated, Retained};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send, msg_send_id};
use objc2_app_kit::NSApplication;
use objc2_foundation::{MainThreadMarker, NSString};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

use crate::app::TwigbirdApp;
use crate::brand;
use crate::theme;
use painter::Painter;
use screen::Screen;

/// Letters are kept in one image of this width; it only grows downwards.
const IMAGE_SIDE: usize = 2048;
/// After this long without a new frame, give back what only drawing needs.
const REST_AFTER: Duration = Duration::from_millis(1000);

/// The time between two frames, at least. Screens don't show more than 120 a second.
const FRAME: Duration = Duration::from_millis(8);

/// Things that wake the window up from outside of it.
#[derive(Debug)]
enum Wake {
    Draw { at: Instant, asked_in_pass: u64 },
    ScreenReader(accesskit_winit::Event),
}

impl From<accesskit_winit::Event> for Wake {
    fn from(event: accesskit_winit::Event) -> Self {
        Self::ScreenReader(event)
    }
}

/// Opens the window and runs the app until it is closed.
pub fn run(window: ViewportBuilder, folder: Option<PathBuf>) -> Result<()> {
    let event_loop = EventLoop::with_user_event().build()?;
    let mut runner = Runner {
        builder: window,
        folder,
        proxy: event_loop.create_proxy(),
        open: None,
        draw_at: None,
        rest_at: None,
        rested: false,
        drawn_at: None,
        failure: None,
    };
    event_loop.run_app(&mut runner)?;
    runner.failure.map_or(Ok(()), Err)
}

struct Runner {
    builder: ViewportBuilder,
    folder: Option<PathBuf>,
    proxy: EventLoopProxy<Wake>,
    open: Option<OpenWindow>,
    draw_at: Option<Instant>,
    rest_at: Option<Instant>,
    /// Whether it has rested since the last frame.
    rested: bool,
    drawn_at: Option<Instant>,
    failure: Option<anyhow::Error>,
}

struct OpenWindow {
    app: TwigbirdApp,
    ctx: egui::Context,
    input: egui_winit::State,
    info: ViewportInfo,
    /// Cut, copy and paste, asked for by a menu instead of the keyboard.
    asked: HashSet<ActionRequested>,
    painter: Painter,
    screen: Screen,
    window: Window,
    started: Instant,
    visible: bool,
}

impl Runner {
    fn draw_soon(&mut self) {
        self.draw_at = Some(Instant::now());
    }

    fn draw_by(&mut self, at: Instant) {
        self.draw_at = Some(self.draw_at.map_or(at, |before| before.min(at)));
    }

    /// Sleeps until there is something to do.
    fn wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if let Some(earliest) = self.drawn_at.map(|at| at + FRAME) {
            self.draw_at = self.draw_at.map(|at| at.max(earliest));
        }
        if self.draw_at.is_some_and(|at| at <= now) {
            self.draw_at = None;
            if let Some(open) = &self.open {
                open.window.request_redraw();
            }
        }
        if self.rest_at.is_some_and(|at| at <= now) {
            // The first time, the graphics chip can still hold on to some of it.
            self.rest_at = (!self.rested).then_some(now + REST_AFTER);
            self.rested = true;
            if let Some(open) = &mut self.open {
                let again = autoreleasepool(|_| {
                    open.painter.rest();
                    open.screen.rest()
                });
                if again {
                    open.window.request_redraw();
                }
            }
        }
        event_loop.set_control_flow(match (self.draw_at, self.rest_at) {
            (Some(a), Some(b)) => ControlFlow::WaitUntil(a.min(b)),
            (Some(at), None) | (None, Some(at)) => ControlFlow::WaitUntil(at),
            (None, None) => ControlFlow::Wait,
        });
    }

    fn stop(&mut self, event_loop: &ActiveEventLoop, failure: Option<anyhow::Error>) {
        self.failure = failure;
        event_loop.exit();
    }
}

impl ApplicationHandler<Wake> for Runner {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.open.is_none() {
            let folder = self.folder.take();
            match OpenWindow::new(event_loop, &self.builder, &self.proxy, folder) {
                Ok(open) => self.open = Some(open),
                Err(err) => return self.stop(event_loop, Some(err)),
            }
        }
        self.draw_soon();
        self.wait(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(open) = &mut self.open else { return };
        match event {
            // The pool lets go of what macOS made for this frame right away,
            // and not some time later.
            WindowEvent::RedrawRequested => {
                self.drawn_at = Some(Instant::now());
                match autoreleasepool(|_| open.draw()) {
                    Ok(true) => self.stop(event_loop, None),
                    Ok(false) => {
                        self.rest_at = Some(Instant::now() + REST_AFTER);
                        self.rested = false;
                    }
                    Err(err) => self.stop(event_loop, Some(err)),
                }
            }
            event => {
                if event == WindowEvent::CloseRequested {
                    // The app gets one frame to say no.
                    open.info.events.push(ViewportEvent::Close);
                    open.ctx.request_repaint();
                }
                if open.input.on_window_event(&open.window, &event).repaint {
                    self.draw_soon();
                }
            }
        }
        self.wait(event_loop);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, wake: Wake) {
        let Some(open) = &mut self.open else { return };
        match wake {
            Wake::Draw { at, asked_in_pass } => {
                // Older wishes were already granted by a newer frame.
                let pass = open.ctx.cumulative_pass_nr();
                if pass == asked_in_pass || pass == asked_in_pass + 1 {
                    self.draw_by(at);
                }
            }
            Wake::ScreenReader(event) => match event.window_event {
                accesskit_winit::WindowEvent::InitialTreeRequested => {
                    open.ctx.enable_accesskit();
                    self.draw_soon();
                }
                accesskit_winit::WindowEvent::ActionRequested(request) => {
                    open.input.on_accesskit_action_request(request);
                    self.draw_soon();
                }
                accesskit_winit::WindowEvent::AccessibilityDeactivated => {
                    open.ctx.disable_accesskit()
                }
            },
        }
        self.wait(event_loop);
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, _: StartCause) {
        self.wait(event_loop);
    }
}

impl OpenWindow {
    fn new(
        event_loop: &ActiveEventLoop,
        builder: &ViewportBuilder,
        proxy: &EventLoopProxy<Wake>,
        folder: Option<PathBuf>,
    ) -> Result<Self> {
        let ctx = egui::Context::default();
        // One more try for frames that turn out to need another layout.
        ctx.options_mut(|o| o.max_passes = 2.try_into().expect("2 is not zero"));

        // Hidden until there is a picture, so it never opens as an empty window.
        let mut builder = builder.clone().with_visible(false);
        if let (Some(size), Some(most)) = (builder.inner_size, largest_screen(event_loop)) {
            builder = builder.with_inner_size(size.min(most));
        }
        let window = egui_winit::create_window(&ctx, event_loop, &builder)?;

        let painter = Painter::new(theme::BG_EDITOR)?;
        let RawWindowHandle::AppKit(handle) = window.window_handle()?.as_raw() else {
            anyhow::bail!("this is not a macOS window");
        };
        // SAFETY: the view of the window made above, and winit runs this on the
        // main thread.
        let screen = unsafe {
            let view = handle.ns_view.as_ptr().cast();
            fill_window(view, theme::BG_EDITOR);
            Screen::new(painter.device.clone(), view)
        }?;
        introduce_app();

        let draw = proxy.clone();
        ctx.set_request_repaint_callback(move |wish| {
            let _ = draw.send_event(Wake::Draw {
                at: Instant::now() + wish.delay,
                asked_in_pass: wish.current_cumulative_pass_nr,
            });
        });

        let mut input = egui_winit::State::new(
            ctx.clone(),
            ViewportId::ROOT,
            event_loop,
            Some(window.scale_factor() as f32),
            event_loop.system_theme(),
            Some(IMAGE_SIDE),
        );
        input.init_accesskit(&window, proxy.clone());

        let app = TwigbirdApp::new(&ctx, folder);
        let mut info = ViewportInfo::default();
        egui_winit::update_viewport_info(&mut info, &ctx, &window, true);

        Ok(Self {
            app,
            ctx,
            input,
            info,
            asked: HashSet::default(),
            painter,
            screen,
            window,
            started: Instant::now(),
            visible: false,
        })
    }

    /// Runs the app once and shows the result. Returns true to close the window.
    fn draw(&mut self) -> Result<bool> {
        egui_winit::update_viewport_info(&mut self.info, &self.ctx, &self.window, false);
        let mut input = self.input.take_egui_input(&self.window);
        input.time = Some(self.started.elapsed().as_secs_f64());
        input.viewports.insert(ViewportId::ROOT, self.info.clone());
        let closing = self.info.close_requested();

        let app = &mut self.app;
        let mut output = self.ctx.run(input, |ctx| app.show(ctx));
        self.info.events.clear();
        self.input
            .handle_platform_output(&self.window, output.platform_output);

        let size = self.window.inner_size();
        if size.width > 0 && size.height > 0 {
            let size = [size.width as usize, size.height as usize];
            let shapes = self.ctx.tessellate(output.shapes, output.pixels_per_point);
            self.painter.plan(
                &shapes,
                &output.textures_delta,
                size,
                output.pixels_per_point,
            )?;
            self.screen
                .show(&mut self.painter, size, self.window.scale_factor())?;
        }
        self.painter.forget(&output.textures_delta.free);

        let commands = output
            .viewport_output
            .remove(&ViewportId::ROOT)
            .map(|v| v.commands)
            .unwrap_or_default();
        let stay = commands.contains(&ViewportCommand::CancelClose);
        egui_winit::process_viewport_commands(
            &self.ctx,
            &mut self.info,
            commands,
            &self.window,
            &mut self.asked,
        );
        self.answer();

        if !std::mem::replace(&mut self.visible, true) {
            self.window.set_visible(true);
        }
        Ok(closing && !stay)
    }

    /// Passes on cut, copy and paste.
    fn answer(&mut self) {
        for action in std::mem::take(&mut self.asked) {
            let event = match action {
                ActionRequested::Cut => egui::Event::Cut,
                ActionRequested::Copy => egui::Event::Copy,
                ActionRequested::Paste => match self.input.clipboard_text() {
                    Some(text) if !text.is_empty() => {
                        egui::Event::Paste(text.replace("\r\n", "\n"))
                    }
                    _ => continue,
                },
                ActionRequested::Screenshot(_) => continue,
            };
            self.input.egui_input_mut().events.push(event);
        }
    }
}

/// Shows for a moment at the edges while the window grows.
///
/// # Safety
/// `view` must be the `NSView` of a window, on the main thread.
unsafe fn fill_window(view: *mut AnyObject, color: egui::Color32) {
    let [r, g, b, a] = color.to_array().map(|part| f64::from(part) / 255.0);
    let window: Option<Retained<AnyObject>> = msg_send_id![view, window];
    let color: Option<Retained<AnyObject>> = msg_send_id![
        class!(NSColor),
        colorWithSRGBRed: r,
        green: g,
        blue: b,
        alpha: a
    ];
    if let (Some(window), Some(color)) = (window, color) {
        let _: () = msg_send![&window, setBackgroundColor: &*color];
    }
}

/// Gives the program its name and icon when it was started on its own. Inside of `Twigbird.app`,
/// macOS knows both already.
fn introduce_app() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: plain calls of AppKit on the main thread, with objects that live long enough.
    unsafe {
        let bundle: Option<Retained<AnyObject>> = msg_send_id![class!(NSBundle), mainBundle];
        let name: Option<Retained<AnyObject>> =
            bundle.and_then(|bundle| msg_send_id![&bundle, bundleIdentifier]);
        if name.is_some() {
            return;
        }
        let app = NSApplication::sharedApplication(mtm);
        let icon: Option<Retained<AnyObject>> = msg_send_id![
            class!(NSData),
            dataWithBytes: brand::ICON_MAC.as_ptr().cast::<c_void>(),
            length: brand::ICON_MAC.len()
        ];
        if let Some(data) = icon {
            let image: Allocated<AnyObject> = msg_send_id![class!(NSImage), alloc];
            let image: Option<Retained<AnyObject>> = msg_send_id![image, initWithData: &*data];
            let _: () = msg_send![&app, setApplicationIconImage: image.as_deref()];
        }
        let menu: Option<Retained<AnyObject>> = msg_send_id![&app, mainMenu];
        let item: Option<Retained<AnyObject>> =
            menu.and_then(|menu| msg_send_id![&menu, itemAtIndex: 0isize]);
        let menu: Option<Retained<AnyObject>> = item.and_then(|item| msg_send_id![&item, submenu]);
        if let Some(menu) = menu {
            let _: () = msg_send![&menu, setTitle: &*NSString::from_str(brand::NAME)];
        }
    }
}

fn largest_screen(event_loop: &ActiveEventLoop) -> Option<egui::Vec2> {
    event_loop
        .available_monitors()
        .map(|monitor| {
            let size = monitor.size().to_logical::<f32>(monitor.scale_factor());
            egui::vec2(size.width, size.height)
        })
        .reduce(egui::Vec2::max)
}
