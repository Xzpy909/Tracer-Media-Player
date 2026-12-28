//! The event loop: it brings the player, the picture and the controls together.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{DeviceId, ElementState, KeyEvent, MouseButton, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, Fullscreen, ResizeDirection, Window, WindowId};

use super::compare::{Comparison, Look};
use super::controls::{Action, COVERED, Controls, EDGE, View, thumbnail_box};
use super::folder::FolderCheck;
use super::frame::{self, edge_at};
use super::updater::UpdateScreen;
use super::video::{VideoRenderer, fit, shape_of};
use crate::media::{EXTENSIONS, StreamKind};
use crate::player::{Player, Step, SubtitleView, clean_up_thumbnails, is_subtitle_name};
use crate::update::{self, Updater};

const SECOND: i64 = 1_000_000_000;
/// How long the controls stay after the last movement of the mouse.
const CONTROLS_STAY: Duration = Duration::from_secs(3);
const FADE: Duration = Duration::from_millis(200);

/// How to start.
#[derive(Debug, Default)]
pub struct Options {
    pub file: Option<PathBuf>,
    /// Where to start playing, in nanoseconds.
    pub start: i64,
    /// Whether to wait at the start.
    pub is_paused: bool,
    /// Whether an update has just started this version.
    pub is_updated: bool,
}

/// What other threads tell the event loop.
#[derive(Debug)]
enum Message {
    /// There is something new to see.
    Wake,
    /// A file, or a folder to check.
    Open(PathBuf),
    /// The window should close.
    Close,
}

/// Opens the window, and returns when it is closed.
pub fn run(options: Options) -> Result<(), Box<dyn std::error::Error>> {
    let events = EventLoop::<Message>::with_user_event().build()?;
    let mut app = App {
        proxy: events.create_proxy(),
        options,
        open: None,
        error: None,
    };
    events.run_app(&mut app)?;
    match app.error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

struct App {
    proxy: EventLoopProxy<Message>,
    options: Options,
    open: Option<Open>,
    error: Option<Box<dyn std::error::Error>>,
}

/// Everything that exists while the window is open. The fields are dropped in
/// this order.
struct Open {
    player: Option<Player>,
    graphics: Graphics,
    egui: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    video: VideoRenderer,
    /// What stands next to the picture of the tracer.
    other: VideoRenderer,
    comparison: Option<Comparison>,
    folder: Option<FolderCheck>,
    is_folder_shown: bool,
    path: PathBuf,
    file_size: Option<u64>,
    controls: Controls,
    window: Arc<Window>,
    proxy: EventLoopProxy<Message>,
    name: String,
    error: Option<String>,
    volume: f32,
    /// The volume to go back to from silence.
    last_volume: f32,
    is_muted: bool,
    is_panel_open: bool,
    /// Whether to show subtitles, also those of the next file.
    wants_subtitles: bool,
    /// The subtitles on the graphics card, and the number of what they show.
    subtitles: Vec<(egui::TextureHandle, [f32; 4])>,
    subtitle_version: Option<u64>,
    modifiers: ModifiersState,
    /// When the mouse was last used.
    active: Instant,
    /// Where it was then.
    cursor: Option<PhysicalPosition<f64>>,
    /// When to draw again.
    next_draw: Option<Instant>,
    is_cursor_shown: bool,
    /// The edge of the window under the mouse.
    edge: Option<ResizeDirection>,
    has_more_fonts: bool,
    update: UpdateScreen,
    /// Whether the video goes on when the update no longer covers it.
    plays_after_update: bool,
    /// What is held above the window.
    held: Option<PathBuf>,
}

struct Graphics {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

impl Graphics {
    fn new(window: &Arc<Window>) -> Result<Graphics, Box<dyn std::error::Error>> {
        let backends = if cfg!(windows) {
            wgpu::Backends::DX12
        } else {
            wgpu::Backends::all()
        };
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_limits: wgpu::Limits {
                    // Larger videos need larger textures.
                    max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
                    ..Default::default()
                },
                ..Default::default()
            }))?;
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or("the graphics card cannot draw in this window")?;
        // The colors are ready for the screen already.
        config.format = config.format.remove_srgb_suffix();
        let formats = surface.get_capabilities(&adapter).formats;
        if !formats.contains(&config.format)
            && let Some(format) = formats.iter().find(|format| !format.is_srgb())
        {
            config.format = *format;
        }
        config.present_mode = wgpu::PresentMode::AutoVsync;
        config.desired_maximum_frame_latency = 1;
        surface.configure(&device, &config);
        Ok(Graphics {
            surface,
            config,
            device,
            queue,
        })
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width > 0 && size.height > 0 {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(&self.device, &self.config);
        }
    }
}

impl App {
    fn close(&mut self, events: &ActiveEventLoop) {
        events.exit();
        // Stops the sound at once.
        self.open = None;
    }
}

impl ApplicationHandler<Message> for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.open.is_some() {
            return;
        }
        match Open::new(events, self.proxy.clone(), self.options.is_updated) {
            Ok(mut open) => {
                if let Some(file) = self.options.file.take() {
                    let plays = !self.options.is_paused;
                    // First it says that it is updated.
                    open.plays_after_update = plays && self.options.is_updated;
                    let plays = plays && !self.options.is_updated;
                    open.open_path(&file, self.options.start, plays);
                }
                self.open = Some(open);
            }
            Err(error) => {
                self.error = Some(error);
                events.exit();
            }
        }
    }

    fn new_events(&mut self, _: &ActiveEventLoop, cause: StartCause) {
        if let (StartCause::ResumeTimeReached { .. }, Some(open)) = (cause, &mut self.open) {
            open.wake();
        }
    }

    fn user_event(&mut self, events: &ActiveEventLoop, message: Message) {
        let Some(open) = &mut self.open else { return };
        match message {
            Message::Wake => open.wake(),
            Message::Open(path) => open.open_path(&path, 0, true),
            Message::Close => self.close(events),
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(open) = &mut self.open else { return };
        match event {
            WindowEvent::CloseRequested => self.close(events),
            WindowEvent::RedrawRequested => open.draw(events),
            event => open.handle(event),
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        let next = self.open.as_ref().and_then(|open| open.next_draw);
        events.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

impl Open {
    fn new(
        events: &ActiveEventLoop,
        proxy: EventLoopProxy<Message>,
        is_updated: bool,
    ) -> Result<Open, Box<dyn std::error::Error>> {
        let attributes = Window::default_attributes()
            .with_title("Tracer Player")
            .with_inner_size(LogicalSize::new(1120.0, 630.0))
            .with_min_inner_size(LogicalSize::new(420.0, 260.0))
            // The controls draw what Windows would put around it.
            .with_decorations(false)
            .with_visible(false);
        let window = Arc::new(events.create_window(attributes)?);
        #[cfg(windows)]
        add_shadow(&window);
        let graphics = Graphics::new(&window)?;
        let context = egui::Context::default();
        let egui = egui_winit::State::new(
            context,
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            Some(graphics.config_limit()),
        );
        let format = graphics.config.format;
        egui.egui_ctx().set_fonts(built_in_fonts());
        let renderer = egui_wgpu::Renderer::new(&graphics.device, format, Default::default());
        let video = VideoRenderer::new(&graphics.device, format);
        let other = VideoRenderer::new(&graphics.device, format);
        window.set_visible(true);
        window.request_redraw();
        let program = std::env::current_exe()?;
        update::clean_up(program.clone());
        std::thread::spawn(clean_up_thumbnails);
        let updater = Updater::new(update::usual_folder(), program, waker(&proxy));
        let update = UpdateScreen::new(updater, is_updated);
        Ok(Open {
            player: None,
            graphics,
            egui,
            renderer,
            video,
            other,
            comparison: None,
            folder: None,
            is_folder_shown: false,
            path: PathBuf::new(),
            file_size: None,
            controls: Controls::default(),
            window,
            proxy,
            name: String::new(),
            error: None,
            volume: 1.0,
            last_volume: 1.0,
            is_muted: false,
            is_panel_open: false,
            wants_subtitles: false,
            subtitles: Vec::new(),
            subtitle_version: None,
            modifiers: ModifiersState::empty(),
            active: Instant::now(),
            cursor: None,
            next_draw: None,
            is_cursor_shown: true,
            edge: None,
            has_more_fonts: false,
            update,
            plays_after_update: false,
            held: None,
        })
    }

    /// Opens a file, or checks a folder.
    fn open_path(&mut self, path: &Path, start: i64, plays: bool) {
        if path.is_dir() {
            self.act(Action::CheckFolder(path.to_owned(), false));
        } else if let Some(player) = &mut self.player
            && is_subtitle_name(path)
        {
            player.add_subtitles(path.to_owned());
            self.wants_subtitles = true;
        } else {
            self.open_file(path, start, plays);
        }
    }

    /// Something for other threads to call when there is news.
    fn waker(&self) -> impl Fn() + Send + Sync + 'static {
        waker(&self.proxy)
    }

    fn open_file(&mut self, path: &Path, start: i64, plays: bool) {
        // The old one has to stop first.
        self.player = None;
        self.comparison = None;
        self.is_folder_shown = false;
        self.path = path.to_owned();
        self.video.clear();
        self.other.clear();
        self.subtitles.clear();
        self.subtitle_version = None;
        self.controls.start_again();
        self.file_size = std::fs::metadata(path).ok().map(|data| data.len());
        self.error = None;
        self.name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        self.active = Instant::now();
        match Player::open(path, start, self.waker()) {
            Ok(mut player) => {
                if plays {
                    player.play();
                }
                self.window
                    .set_title(&format!("{} - Tracer Player", self.name));
                self.player = Some(player);
                self.set_volume();
                self.fit_window();
            }
            Err(error) => {
                self.window.set_title("Tracer Player");
                self.error = Some(error.to_string());
            }
        }
        self.add_fonts();
        self.window.request_redraw();
    }

    /// Gives the window the shape of the video.
    fn fit_window(&self) {
        if self.window.fullscreen().is_some() || self.window.is_maximized() {
            return;
        }
        let Some(video) = self.player.as_ref().and_then(|player| {
            player
                .streams()
                .iter()
                .find_map(|stream| stream.video.as_ref())
        }) else {
            return;
        };
        let size = (video.width as f32, video.height as f32);
        let (width, height) = shape_of(size, video.pixel_aspect, video.rotation / 90);
        if !(width > 0.0 && height > 0.0) {
            return;
        }
        let screen = self.window.current_monitor().map(|monitor| monitor.size());
        let screen = screen.unwrap_or(PhysicalSize::new(1920, 1080));
        let scale = self.window.scale_factor() as f32;
        let room = (screen.width as f32 * 0.75, screen.height as f32 * 0.75);
        // Small videos would leave no room for the controls.
        let factor = (640.0 * scale / width).max(1.0);
        let factor = factor.min(room.0 / width).min(room.1 / height);
        let size = PhysicalSize::new((width * factor) as u32, (height * factor) as u32);
        let _ = self.window.request_inner_size(size);
    }

    /// Adds the fonts of Windows, once there is something to write that the
    /// built-in font may lack. They are large.
    fn add_fonts(&mut self) {
        let streams = self
            .player
            .as_ref()
            .map_or(&[][..], |player| player.streams());
        let titles = streams.iter().filter_map(|stream| stream.title.as_deref());
        let mut letters = titles.chain([self.name.as_str()]).flat_map(str::chars);
        if self.has_more_fonts || letters.all(|letter| letter < '\u{250}') {
            return;
        }
        self.has_more_fonts = true;
        let folder = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_default();
        let mut fonts = built_in_fonts();
        for name in [
            "segoeui.ttf",
            "YuGothM.ttc",
            "msyh.ttc",
            "malgun.ttf",
            "seguisym.ttf",
        ] {
            let Ok(data) = std::fs::read(folder.join("Fonts").join(name)) else {
                continue;
            };
            fonts
                .font_data
                .insert(name.into(), Arc::new(egui::FontData::from_owned(data)));
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push(name.into());
        }
        self.egui.egui_ctx().set_fonts(fonts);
    }

    fn set_volume(&mut self) {
        let volume = if self.is_muted { 0.0 } else { self.volume };
        if let Some(player) = &mut self.player {
            player.set_volume(volume);
        }
    }

    /// Whether there is anything to see of the window.
    fn is_hidden(&self) -> bool {
        let size = self.window.inner_size();
        size.width == 0 || size.height == 0 || self.window.is_minimized() == Some(true)
    }

    fn wake(&mut self) {
        if self.is_hidden() {
            // Nobody asks to draw then, but playing goes on.
            self.advance();
            self.next_draw = Some(Instant::now() + Duration::from_millis(50));
        } else {
            self.next_draw = None;
            self.window.request_redraw();
        }
    }

    fn advance(&mut self) {
        let Some(player) = &mut self.player else {
            return;
        };
        if let Some(shown) = player.tick() {
            let streams = player.streams().iter();
            let mut formats = streams.filter(|stream| stream.kind == StreamKind::Video);
            let color = formats
                .find_map(|stream| stream.video.as_ref())
                .map(|video| video.color);
            let color = color.unwrap_or(crate::media::Color::UNKNOWN);
            let Graphics { device, queue, .. } = &self.graphics;
            let start = Instant::now();
            self.video.set_picture(device, queue, &shown.picture, color);
            player.add_time(Step::Upload, start.elapsed());
        }
    }

    /// Gets the subtitles for the picture, and uploads them if they are new.
    fn advance_subtitles(&mut self, opacity: f32) {
        let area = self.video_area();
        let scale = self.window.scale_factor() as f32;
        let Some(player) = &mut self.player else {
            return;
        };
        if self.wants_subtitles && player.subtitles().is_none() {
            let mut tracks = player.subtitle_tracks();
            tracks.retain(|track| track.obstacle.is_none());
            let first = tracks.iter().min_by_key(|track| !track.is_default);
            if let Some(track) = first {
                player.select_subtitles(Some(track.id));
            }
        }
        let [left, top, width, height] = area;
        let covered = if opacity > 0.0 { COVERED * scale } else { 0.0 };
        let (overlay, version) = player.look_at_subtitles(SubtitleView {
            time: 0,
            size: (width as u32, height as u32),
            border: (left, top),
            covered: (covered - top).max(0.0),
        });
        if self.subtitle_version == Some(version) {
            return;
        }
        self.subtitle_version = Some(version);
        let context = self.egui.egui_ctx();
        let limit = self.graphics.config_limit();
        let parts = overlay.parts.iter();
        let parts = parts.filter(|part| part.size.iter().all(|&side| side <= limit));
        self.subtitles = parts
            .map(|part| {
                let image = egui::ColorImage::from_rgba_premultiplied(part.size, &part.pixels);
                let options = egui::TextureOptions::LINEAR;
                (
                    context.load_texture("subtitles", image, options),
                    part.place,
                )
            })
            .collect();
    }

    /// Where the video is in the window, as left, top, width and height in
    /// pixels. Without a video, it is the whole window.
    fn video_area(&self) -> [f32; 4] {
        let window = self.window.inner_size();
        let window = (window.width as f32, window.height as f32);
        let mut streams = self.player.iter().flat_map(|player| player.streams());
        let shape = streams
            .find_map(|stream| stream.video.as_ref())
            .map(|video| {
                let size = (video.width as f32, video.height as f32);
                shape_of(size, video.pixel_aspect, video.rotation / 90)
            });
        let shape = shape.filter(|(width, height)| *width > 0.0 && *height > 0.0);
        fit(shape.unwrap_or(window), window)
    }

    /// Gets FFmpeg's version of the picture, while paused.
    fn advance_comparison(&mut self) {
        let (Some(comparison), Some(player)) = (&mut self.comparison, &self.player) else {
            return;
        };
        let Some(shown) = player.current().filter(|_| !player.is_playing()) else {
            return self.other.clear();
        };
        let is_new = comparison.update(shown);
        let answer = comparison.answer(shown.time);
        let versions = answer.and_then(|answer| answer.result.as_ref().ok());
        let picture = versions.and_then(|versions| match comparison.look {
            Look::Split => Some(&versions.reference),
            Look::Difference => versions.difference.as_ref(),
        });
        let Some(picture) = picture else {
            return self.other.clear();
        };
        if is_new || !self.other.has_picture() {
            let mut streams = player.streams().iter();
            let format = streams.find_map(|stream| stream.video.as_ref());
            let color = format.map_or(crate::media::Color::UNKNOWN, |video| video.color);
            let Graphics { device, queue, .. } = &self.graphics;
            self.other.set_picture(device, queue, picture, color);
        }
    }

    fn handle(&mut self, event: WindowEvent) {
        match &event {
            WindowEvent::Resized(size) => self.graphics.resize(*size),
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::DroppedFile(path) => {
                self.held = None;
                // An update is not left by accident.
                if !self.update.is_large() {
                    self.open_path(&path.clone(), 0, true);
                }
                return;
            }
            WindowEvent::HoveredFile(path) => {
                self.held = Some(path.clone());
                return self.window.request_redraw();
            }
            WindowEvent::HoveredFileCancelled => {
                self.held = None;
                return self.window.request_redraw();
            }
            // The sources in the list are typed.
            WindowEvent::KeyboardInput { event, .. }
                if self.update.is_list() && event.logical_key != Key::Named(NamedKey::Escape) => {}
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed {
                    self.press(event);
                }
                // The controls need no keys, and would take them away.
                return;
            }
            WindowEvent::CursorMoved { position, .. } => {
                // Windows also sends this when the mouse stays where it is.
                if self.cursor != Some(*position) {
                    self.cursor = Some(*position);
                    self.active = Instant::now();
                    if let Some(player) = &self.player {
                        // Without the mouse, nobody would see them.
                        let scale = self.window.scale_factor() as f32;
                        player.start_thumbnails(thumbnail_box(scale));
                    }
                }
            }
            // Clicks keep the controls, but only moving brings them back.
            WindowEvent::MouseInput { .. } if self.opacity() > 0.0 => {
                self.active = Instant::now();
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor = None;
                self.active = Instant::now() - CONTROLS_STAY;
            }
            _ => {}
        }
        if self.handle_edge(&event) {
            return;
        }
        let response = self.egui.on_window_event(&self.window, &event);
        if response.repaint || matches!(event, WindowEvent::Resized(_)) {
            self.window.request_redraw();
        }
    }

    /// Resizes the window by its edges. Returns whether the controls should not
    /// see the event.
    fn handle_edge(&mut self, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                let is_fixed = self.window.fullscreen().is_some() || self.window.is_maximized();
                // Dragging something to the edge is not about the window.
                let is_busy = self.egui.egui_ctx().input(|input| input.pointer.any_down());
                let size = self.window.inner_size();
                let edge = edge_at(
                    position.x,
                    position.y,
                    size.width,
                    size.height,
                    self.window.scale_factor(),
                );
                let edge = edge.filter(|_| !is_fixed && !is_busy);
                if edge == self.edge {
                    return edge.is_some();
                }
                let was_inside = self.edge.is_none();
                self.edge = edge;
                self.window
                    .set_cursor(edge.map_or(CursorIcon::Default, CursorIcon::from));
                if edge.is_some() && was_inside {
                    // To the controls, the mouse has left.
                    let device_id = DeviceId::dummy();
                    let left = WindowEvent::CursorLeft { device_id };
                    let _ = self.egui.on_window_event(&self.window, &left);
                }
                self.window.request_redraw();
                edge.is_some()
            }
            WindowEvent::CursorLeft { .. } => {
                self.edge = None;
                false
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let Some(edge) = self.edge else { return false };
                // Not every system can do this, and then nothing happens.
                let _ = self.window.drag_resize_window(edge);
                true
            }
            _ => false,
        }
    }

    /// The keys are those of YouTube, as far as they make sense here.
    fn press(&mut self, event: &KeyEvent) {
        let by = |open: &mut Open, seconds: i64| {
            if let Some(player) = &mut open.player {
                let from = player.position();
                player.seek(from + seconds * SECOND);
                open.controls.glide(from, player.position());
                open.controls.skip(seconds);
            }
        };
        let is_control = self.modifiers.control_key();
        let is_paused = self
            .player
            .as_ref()
            .is_some_and(|player| !player.is_playing());
        if self.update.is_large() {
            match event.logical_key.as_ref() {
                Key::Named(NamedKey::Escape) => self.act(Action::CloseUpdate),
                Key::Character("q" | "Q") => self.act(Action::CloseWindow),
                _ => {}
            }
            return;
        }
        match event.logical_key.as_ref() {
            Key::Character("u" | "U") if is_control => self.act(Action::ShowUpdate),
            Key::Character("o" | "O") if is_control => self.act(Action::OpenFile),
            Key::Character("i" | "I") if is_control => self.act(Action::TogglePanel),
            Key::Character("d" | "D") if is_control => self.act(Action::ToggleCompare),
            _ if is_control || self.modifiers.alt_key() => return,
            Key::Character("q" | "Q") => self.act(Action::CloseWindow),
            _ if self.is_folder_shown => {
                if event.logical_key == Key::Named(NamedKey::Escape) {
                    self.act(Action::CloseFolder);
                }
            }
            Key::Character("n" | "N") if self.comparison.is_some() => {
                self.act(Action::Difference(true));
            }
            Key::Character("p" | "P") if self.comparison.is_some() => {
                self.act(Action::Difference(false));
            }
            Key::Character("d" | "D") if self.comparison.is_some() => {
                self.act(Action::ToggleLook);
            }
            Key::Named(NamedKey::Space) | Key::Character("k" | "K") if !event.repeat => {
                self.act(Action::TogglePlay);
            }
            Key::Named(NamedKey::ArrowLeft) => by(self, -5),
            Key::Named(NamedKey::ArrowRight) => by(self, 5),
            Key::Character("j" | "J") => by(self, -10),
            Key::Character("l" | "L") => by(self, 10),
            Key::Named(NamedKey::ArrowUp) => self.act(Action::Volume(self.volume + 0.05)),
            Key::Named(NamedKey::ArrowDown) => self.act(Action::Volume(self.volume - 0.05)),
            Key::Character("m" | "M") if !event.repeat => self.act(Action::ToggleMute),
            Key::Character("c" | "C") if !event.repeat => self.act(Action::ToggleSubtitles),
            Key::Character("f" | "F") if !event.repeat => self.act(Action::ToggleFullscreen),
            Key::Named(NamedKey::Escape) => {
                if self.window.fullscreen().is_some() {
                    self.act(Action::ToggleFullscreen);
                }
            }
            Key::Character(",") if is_paused => {
                self.player.iter_mut().for_each(Player::step_back);
            }
            Key::Character(".") if is_paused => {
                self.player.iter_mut().for_each(Player::step_forward);
            }
            Key::Character(digit) if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() => {
                let tenths = i64::from(digit.as_bytes()[0] - b'0');
                if let Some(player) = &mut self.player {
                    let from = player.position();
                    player.seek(player.duration() / 10 * tenths);
                    self.controls.glide(from, player.position());
                }
            }
            _ => return,
        }
        self.window.request_redraw();
    }

    fn act(&mut self, action: Action) {
        match action {
            Action::TogglePlay => {
                if let Some(player) = &mut self.player {
                    if player.is_playing() {
                        player.pause()
                    } else {
                        player.play()
                    }
                    self.controls.flash(player.is_playing());
                }
            }
            Action::Seek(time) => self.player.iter_mut().for_each(|player| player.seek(time)),
            Action::Volume(volume) => {
                self.volume = volume.clamp(0.0, 1.0);
                self.is_muted = false;
                self.set_volume();
            }
            Action::ToggleMute => {
                if self.volume > 0.0 {
                    self.is_muted = !self.is_muted;
                } else {
                    self.volume = self.last_volume;
                }
                self.set_volume();
            }
            Action::ToggleFullscreen => {
                let is_on = self.window.fullscreen().is_some();
                // Without decorations, winit leaves the taskbar free if the
                // window was maximized. In full screen they are not drawn.
                self.window.set_decorations(!is_on);
                self.window
                    .set_fullscreen((!is_on).then_some(Fullscreen::Borderless(None)));
            }
            Action::Minimize => self.window.set_minimized(true),
            Action::ToggleMaximize => self.window.set_maximized(!self.window.is_maximized()),
            Action::CloseWindow => {
                let _ = self.proxy.send_event(Message::Close);
            }
            Action::MoveWindow => {
                let _ = self.window.drag_window();
                // Not every system tells when the button is released after this.
                let release = WindowEvent::MouseInput {
                    device_id: DeviceId::dummy(),
                    state: ElementState::Released,
                    button: MouseButton::Left,
                };
                let _ = self.egui.on_window_event(&self.window, &release);
            }
            Action::WindowMenu(place) => {
                self.window
                    .show_window_menu(LogicalPosition::new(place.x, place.y));
            }
            Action::TogglePanel => self.is_panel_open = !self.is_panel_open,
            Action::Audio(index) => {
                self.player
                    .iter_mut()
                    .for_each(|player| player.select_audio(index));
            }
            Action::Subtitles(id) => {
                self.wants_subtitles = id.is_some();
                self.player
                    .iter_mut()
                    .for_each(|player| player.select_subtitles(id));
            }
            Action::ToggleSubtitles => {
                self.wants_subtitles = !self.wants_subtitles;
                if let Some(player) = &mut self.player {
                    let last = player.last_subtitles();
                    player.select_subtitles(last.filter(|_| self.wants_subtitles));
                }
            }
            Action::OpenFile => self.ask_for_file(),
            Action::Copy(text) => self.egui.set_clipboard_text(text),
            Action::Save(text) => self.ask_where_to_save(text),
            Action::Open(path, start) => {
                // It waits at the place where something is wrong.
                self.open_file(&path, start, false);
            }
            Action::ChooseFolder => self.ask_for_folder(),
            Action::CheckFolder(folder, is_whole) => {
                self.player.iter_mut().for_each(Player::pause);
                self.folder = Some(FolderCheck::start(&folder, is_whole, self.waker()));
                self.is_folder_shown = true;
            }
            Action::ShowFolder => {
                self.player.iter_mut().for_each(Player::pause);
                self.is_folder_shown = true;
            }
            Action::CloseFolder => {
                self.folder = None;
                self.is_folder_shown = false;
            }
            Action::ToggleCompare => {
                self.other.clear();
                if self.comparison.take().is_none()
                    && let Some(player) = &mut self.player
                {
                    player.pause();
                    self.comparison = Some(Comparison::start(&self.path, self.waker()));
                }
            }
            Action::Difference(is_forward) => {
                if let (Some(comparison), Some(player)) = (&self.comparison, &mut self.player) {
                    let shown = player.current().map(|shown| shown.time);
                    let time = shown.unwrap_or_else(|| player.position());
                    if let Some(time) = comparison.neighbor(time, is_forward) {
                        player.pause();
                        player.seek(time);
                    }
                }
            }
            Action::Tolerance(tolerance) => {
                if let Some(comparison) = &mut self.comparison {
                    comparison.tolerance = tolerance;
                }
            }
            Action::ToggleLook => {
                self.other.clear();
                if let Some(comparison) = &mut self.comparison {
                    comparison.look = match comparison.look {
                        Look::Split => Look::Difference,
                        Look::Difference => Look::Split,
                    };
                }
            }
            Action::Split(split) => {
                if let Some(comparison) = &mut self.comparison {
                    comparison.split = split;
                }
            }
            Action::ShowUpdate => {
                let player = self.player.as_mut().filter(|player| player.is_playing());
                self.plays_after_update = player.is_some();
                player.into_iter().for_each(Player::pause);
                self.update.open();
            }
            Action::CloseUpdate => {
                self.update.close();
                self.play_on();
            }
            Action::KeepWatching => {
                self.update.make_small();
                self.plays_after_update = true;
                self.play_on();
            }
            Action::Restart => self.restart(),
        }
        self.window.request_redraw();
    }

    /// Goes on after an update has covered the video.
    fn play_on(&mut self) {
        if std::mem::take(&mut self.plays_after_update) {
            self.player.iter_mut().for_each(Player::play);
        }
        // The controls are there again for a moment.
        self.active = Instant::now();
    }

    /// Starts the new version where this one stops.
    fn restart(&mut self) {
        let mut command = std::process::Command::new(self.update.updater().program());
        command.arg("--updated");
        if let Some(player) = &self.player {
            let time = player.position().max(0);
            command.arg(&self.path);
            command.args(["--at", &format!("{}.{:09}", time / SECOND, time % SECOND)]);
            if !self.plays_after_update {
                command.arg("--paused");
            }
        }
        if let Err(error) = command.spawn() {
            self.update
                .fail(format!("The new version cannot be started: {error}"));
        } else {
            self.act(Action::CloseWindow);
        }
    }

    fn ask_for_file(&self) {
        let dialog = rfd::FileDialog::new()
            .add_filter("Videos", EXTENSIONS)
            .add_filter(
                "Subtitles",
                &[
                    "srt", "ass", "ssa", "vtt", "sup", "idx", "sub", "ttml", "dfxp", "xml", "smi",
                    "stl", "scc", "mcc", "usf", "lrc",
                ],
            )
            .add_filter("All files", &["*"])
            .set_parent(&self.window);
        let proxy = self.proxy.clone();
        // The video goes on while the dialog is open.
        std::thread::spawn(move || {
            if let Some(path) = dialog.pick_file() {
                let _ = proxy.send_event(Message::Open(path));
            }
        });
    }

    fn ask_for_folder(&self) {
        let dialog = rfd::FileDialog::new().set_parent(&self.window);
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            if let Some(path) = dialog.pick_folder() {
                let _ = proxy.send_event(Message::Open(path));
            }
        });
    }

    fn ask_where_to_save(&self, text: String) {
        let dialog = rfd::FileDialog::new()
            .add_filter("Text", &["txt"])
            .set_file_name("tracer-gaps.txt")
            .set_parent(&self.window);
        std::thread::spawn(move || {
            if let Some(path) = dialog.save_file()
                && let Err(error) = std::fs::write(path, text)
            {
                rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Error)
                    .set_title("Tracer Player")
                    .set_description(format!("The report cannot be saved: {error}"))
                    .show();
            }
        });
    }

    /// How visible the controls are, from 0 to 1.
    fn opacity(&self) -> f32 {
        if self.player.is_none() || self.is_folder_shown || self.controls.is_busy() {
            return 1.0;
        }
        let over = self.active.elapsed().saturating_sub(CONTROLS_STAY);
        1.0 - (over.as_secs_f32() / FADE.as_secs_f32()).min(1.0)
    }

    fn draw(&mut self, events: &ActiveEventLoop) {
        self.advance();
        self.advance_comparison();
        let start = Instant::now();
        if self.volume > 0.0 && !self.controls.is_volume_dragged() {
            self.last_volume = self.volume;
        }
        let is_covered = self.update.is_large();
        let opacity = if is_covered { 0.0 } else { self.opacity() };
        self.advance_subtitles(opacity);
        let area = self.video_area();
        let input = self.egui.take_egui_input(&self.window);
        let is_fullscreen = self.window.fullscreen().is_some();
        let corner = if is_fullscreen { EDGE } else { frame::BUTTONS };
        let circle = if self.update.is_small() { 40.0 } else { 0.0 };
        let view = View {
            name: &self.name,
            volume: self.volume,
            is_muted: self.is_muted,
            is_fullscreen,
            is_panel_open: self.is_panel_open && !is_covered,
            opacity,
            error: self.error.as_deref(),
            comparison: self.comparison.as_ref(),
            has_folder: self.folder.is_some(),
            area,
            refresh_rate: self.refresh_rate(),
            file_size: self.file_size,
            held: self.held.as_deref(),
            taken: corner + circle,
        };
        let mut actions = Vec::new();
        let output = self.egui.egui_ctx().clone().run_ui(input, |ui| {
            // Two versions of a picture are compared without anything on them.
            if self.comparison.is_none() && !self.is_folder_shown {
                draw_subtitles(ui, area, &self.subtitles);
            }
            let folder = self.folder.as_mut().filter(|_| self.is_folder_shown);
            let window = ui.max_rect();
            // The other screens would be too much below an update.
            if !is_covered || (self.player.is_some() && folder.is_none()) {
                actions.extend(self.controls.show(ui, self.player.as_ref(), folder, &view));
            }
            if is_covered {
                let has_video = self.player.is_some() && !self.is_folder_shown;
                self.update.show(ui, window, has_video, &mut actions);
                frame::buttons(ui, window, &view, &mut actions);
            } else if self.update.is_small() && opacity > 0.0 {
                let y = window.top() + EDGE + frame::HEIGHT / 2.0;
                let place = egui::pos2(window.right() - corner, y);
                ui.multiply_opacity(opacity);
                self.update.show_small(ui, place, &mut actions);
            }
        });
        self.egui.handle_platform_output_with_event_loop(
            &self.window,
            events,
            output.platform_output,
        );
        let shows_cursor =
            opacity > 0.0 || is_covered || self.is_panel_open || self.is_folder_shown;
        if shows_cursor != self.is_cursor_shown {
            self.window.set_cursor_visible(shows_cursor);
            self.is_cursor_shown = shows_cursor;
        }
        let repaint = output.viewport_output.get(&egui::ViewportId::ROOT);
        let repaint = repaint.map_or(Duration::MAX, |viewport| viewport.repaint_delay);
        let jobs = self
            .egui
            .egui_ctx()
            .tessellate(output.shapes, output.pixels_per_point);
        let waited = self.paint(&jobs, output.textures_delta, output.pixels_per_point);
        if let Some(player) = &self.player {
            let time = start.elapsed().saturating_sub(waited);
            player.add_time(Step::Window, time);
        }
        self.plan_next_draw(opacity, repaint);
        for action in actions {
            self.act(action);
        }
    }

    /// How often the screen shows something new in a second. Only the panel
    /// needs it.
    fn refresh_rate(&self) -> Option<f64> {
        if !self.is_panel_open {
            return None;
        }
        let rate = self.window.current_monitor()?.refresh_rate_millihertz()?;
        Some(f64::from(rate) / 1000.0)
    }

    /// Finds out when something will look different.
    fn plan_next_draw(&mut self, opacity: f32, repaint: Duration) {
        let now = Instant::now();
        let mut next = now.checked_add(repaint);
        let mut sooner = |after: Duration| {
            next = Some(next.map_or(now + after, |next| next.min(now + after)));
        };
        if let Some(player) = &self.player
            && player.is_playing()
        {
            // The time in the controls, and the end of the file.
            sooner(Duration::from_millis(100));
            if let Some(time) = player.next_time()
                && !player.is_waiting()
            {
                let left = (time - player.position()).max(0);
                sooner(Duration::from_nanos(left.unsigned_abs()));
            }
        }
        if self.player.is_some() && opacity > 0.0 {
            // The controls start to fade, or go on with it.
            let left = CONTROLS_STAY.saturating_sub(self.active.elapsed());
            sooner(left.max(Duration::from_millis(16)));
        }
        self.next_draw = next;
    }

    /// Draws the window. Returns how long it had to wait for the screen.
    fn paint(
        &mut self,
        jobs: &[egui::ClippedPrimitive],
        textures: egui::TexturesDelta,
        pixels_per_point: f32,
    ) -> Duration {
        let Graphics {
            surface,
            config,
            device,
            queue,
        } = &mut self.graphics;
        for (id, deltas) in &textures.set {
            for delta in deltas {
                self.renderer.update_texture(device, queue, *id, delta);
            }
        }
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [config.width, config.height],
            pixels_per_point,
        };
        use wgpu::CurrentSurfaceTexture::*;
        let start = Instant::now();
        let texture = surface.get_current_texture();
        let mut waited = start.elapsed();
        let target = match texture {
            Success(target) => Some(target),
            Suboptimal(target) => Some(target),
            Outdated | Lost => {
                surface.configure(device, config);
                self.window.request_redraw();
                None
            }
            Timeout | Occluded | Validation => None,
        };
        if let Some(target) = target {
            let view = target.texture.create_view(&Default::default());
            let mut encoder = device.create_command_encoder(&Default::default());
            let mut buffers =
                self.renderer
                    .update_buffers(device, queue, &mut encoder, jobs, &screen);
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                })
                .forget_lifetime();
            let streams = self
                .player
                .as_ref()
                .map_or(&[][..], |player| player.streams());
            let format = streams.iter().find_map(|stream| stream.video.as_ref());
            let size = (config.width, config.height);
            let comparison = self
                .comparison
                .as_ref()
                .filter(|_| self.other.has_picture());
            let border = comparison.map_or(size.0, |comparison| match comparison.look {
                Look::Split => (comparison.split * size.0 as f32).round() as u32,
                Look::Difference => 0,
            });
            self.video.draw(device, &mut pass, size, format, 0..border);
            self.other
                .draw(device, &mut pass, size, format, border..size.0);
            self.renderer.render(&mut pass, jobs, &screen);
            drop(pass);
            buffers.push(encoder.finish());
            queue.submit(buffers);
            self.window.pre_present_notify();
            let start = Instant::now();
            queue.present(target);
            waited += start.elapsed();
        }
        for id in &textures.free {
            self.renderer.free_texture(id);
        }
        waited
    }
}

/// Lets Windows draw the shadow of a window that has no frame.
///
/// The shadow of winit takes a row of pixels at the top. Windows then squeezes
/// the picture into what is left, and nothing in the window is sharp.
#[cfg(windows)]
fn add_shadow(window: &Window) {
    use windows_sys::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea;
    use windows_sys::Win32::UI::Controls::MARGINS;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(RawWindowHandle::Win32(handle)) = window.window_handle().map(|it| it.as_raw()) else {
        return;
    };
    // Windows draws the shadow for any frame. This one is below the picture.
    let margins = MARGINS {
        cxLeftWidth: 0,
        cxRightWidth: 0,
        cyTopHeight: 1,
        cyBottomHeight: 0,
    };
    // Without it, only the shadow is missing.
    unsafe { DwmExtendFrameIntoClientArea(handle.hwnd.get() as _, &margins) };
}

fn waker(proxy: &EventLoopProxy<Message>) -> impl Fn() + Send + Sync + 'static {
    let proxy = proxy.clone();
    move || {
        // It only fails when the window is gone.
        let _ = proxy.send_event(Message::Wake);
    }
}

/// Lays the subtitles over a video that is in this area, in pixels.
fn draw_subtitles(ui: &egui::Ui, area: [f32; 4], parts: &[(egui::TextureHandle, [f32; 4])]) {
    let scale = ui.ctx().pixels_per_point();
    let [left, top, width, height] = area.map(|length| length / scale);
    let whole = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
    for (texture, place) in parts {
        let min = egui::pos2(left + place[0] * width, top + place[1] * height);
        let size = egui::vec2(place[2] * width, place[3] * height);
        let place = egui::Rect::from_min_size(min, size);
        ui.painter()
            .image(texture.id(), place, whole, egui::Color32::WHITE);
    }
}

/// Roboto and Roboto Mono, and the fonts of egui for what it lacks.
fn built_in_fonts() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    let data = egui::FontData::from_static(include_bytes!("fonts/Roboto.ttf"));
    fonts.font_data.insert("Roboto".into(), Arc::new(data));
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "Roboto".into());
    let data = egui::FontData::from_static(include_bytes!("fonts/RobotoMono.ttf"));
    fonts.font_data.insert("Roboto Mono".into(), Arc::new(data));
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .insert(0, "Roboto Mono".into());
    fonts
}

impl Graphics {
    fn config_limit(&self) -> usize {
        self.device.limits().max_texture_dimension_2d as usize
    }
}
