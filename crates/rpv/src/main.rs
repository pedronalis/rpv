mod gpu;

use rpv::timing;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

struct Opts {
    log_timing: Option<String>,
    duration: Option<Duration>,
    monitor: Option<String>,
    file: Option<std::path::PathBuf>,
    dump_frame: Option<std::path::PathBuf>,
    text_test: Option<String>,
    text_font: Option<std::path::PathBuf>,
}

fn parse_args() -> Result<Opts, String> {
    let mut opts = Opts { log_timing: None, duration: None, monitor: None, file: None, dump_frame: None, text_test: None, text_font: None };
    let mut test_pattern = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--text-test" => opts.text_test = Some(args.next().ok_or("missing text")?),
            "--text-font" => opts.text_font = Some(args.next().ok_or("missing font")?.into()),
            "--test-pattern" => test_pattern = true,
            "--dump-frame" => opts.dump_frame = Some(args.next().ok_or("missing dump path")?.into()),
            "--log-timing" => opts.log_timing = Some(args.next().ok_or("--log-timing precisa de um caminho")?),
            "--monitor" => opts.monitor = Some(args.next().ok_or("--monitor precisa do nome da saída (ex.: DP-4)")?),
            "--duration" => {
                let s: f64 = args.next().and_then(|s| s.parse().ok()).ok_or("--duration precisa de segundos")?;
                opts.duration = Some(Duration::from_secs_f64(s));
            }
            other if other.starts_with('-') => return Err(format!("opção desconhecida: {other}")),
            path if opts.file.is_none() => opts.file = Some(path.into()),
            _ => return Err("only one input file is accepted".into()),
        }
    }
    if !test_pattern && opts.file.is_none() {
        return Err("uso: rpv --test-pattern [--monitor <saída>] [--log-timing <csv>] [--duration <segundos>]".into());
    }
    Ok(opts)
}

struct App {
    opts: Opts,
    window: Option<Window>,
    gpu: Option<gpu::Gpu>,
    log: Option<BufWriter<File>>,
    started: Option<Instant>,
    bar_x: u32,
    playback: Option<rpv::playback::Playback>,
    paused: bool,
    text_renderer: rpv::overlay::TextRenderer,
    overlay: Option<Vec<u32>>,
    overlay_key: String,
    osd: rpv::osd::Visibility,
    epoch: Instant,
    error: Option<String>,
}

impl App {
    fn fail(&mut self, el: &ActiveEventLoop, e: impl std::fmt::Display) {
        self.error = Some(e.to_string());
        el.exit();
    }

    fn save_position(&self) {
        if let (Some(path), Some(p)) = (&self.opts.file, &self.playback) {
            let position = rpv::controls::Position { path: path.clone(), seconds: p.audio.clock().max(0.0), audio_idx: p.audio_index.map_or(-1, |i| i as i32), sub_idx: p.subtitle_index.map_or(-1, |i| i as i32) };
            if let Err(e) = rpv::controls::save_position(&rpv::controls::state_path(), &position, p.duration().map(|d| d.as_secs_f64())) { eprintln!("rpv: salvando posição: {e}"); }
        }
    }
    fn seek_by(&mut self, el: &ActiveEventLoop, delta: f64) {
        if let Some(p) = &mut self.playback {
            let time = (p.audio.clock()+delta).max(0.0);
            if let Err(e) = p.seek(time) { self.fail(el, e); }
            else { eprintln!("rpv: busca={time:.3}"); }
        }
        if let Some(g) = &mut self.gpu { g.video_pts = None; }
    }
    fn adjacent(&mut self, el: &ActiveEventLoop, delta: isize) {
        let Some(path) = &self.opts.file else { return; };
        let files = match rpv::controls::siblings(path) { Ok(f) => f, Err(e) => return self.fail(el, e) };
        let Some(index) = files.iter().position(|f| f == path) else { return; };
        let Some(next) = index.checked_add_signed(delta).and_then(|i| files.get(i)).cloned() else { return; };
        self.save_position();
        match rpv::playback::Playback::open(&next) {
            Ok(mut p) => {
                if let Ok(Some(saved)) = rpv::controls::load_position(&rpv::controls::state_path(), &next) { if let Err(e) = p.seek(saved.seconds) { return self.fail(el, e); } }
                self.text_renderer = rpv::overlay::TextRenderer::new(p.demux.attachments(), self.opts.text_font.as_deref());
                self.overlay_key.clear();
                self.playback = Some(p); self.opts.file = Some(next); self.paused = false;
                if let Some(g) = &mut self.gpu { g.video_pts = None; }
            }
            Err(e) => self.fail(el, e)
        }
    }
    fn frame(&mut self, el: &ActiveEventLoop) {
        let Some(gpu) = self.gpu.as_mut() else { return };
        let step = (gpu.extent().width / 240).max(1);
        let t0 = Instant::now();
        self.started.get_or_insert_with(Instant::now);
        let drawn = if let Some(media) = self.playback.as_mut() {
            let target = gpu.presentation_target_ns();
            let clock = media.audio.clock();
            let position = clock + if self.paused { 0.0 } else { target.saturating_sub(rpv_bridge::monotonic_ns()) as f64/1e9 };
            if let Err(e) = media.advance(position) { return self.fail(el, e); }
            if let Some(frame) = &media.current {
                gpu.stamp((rpv::playback::seconds(frame.pts, media.time_base)*1e6).round() as i64, target, (position*1e9) as i64, self.paused);
                let text = self.opts.text_test.clone().unwrap_or_else(|| media.subtitle(position));
                let visible = self.osd.visible(self.epoch.elapsed());
                let progress = if visible { Some(media.duration().map_or(0.0, |d| position/d.as_secs_f64().max(0.001))) } else { None };
                if let Some(window) = &self.window { window.set_cursor_visible(visible); }
                let screen = gpu.extent();
                let key = format!("{}x{}:{:?}:{text}",screen.width,screen.height,progress.map(|p| (p*screen.width as f64) as u32));
                if key != self.overlay_key {
                    self.overlay_key = key;
                    self.overlay = if text.is_empty() && progress.is_none() { None } else {
                        match self.text_renderer.pack(&text, screen.width, screen.height, (frame.height as f64*(screen.width as f64/frame.width as f64).min(screen.height as f64/frame.height as f64)).round() as u32, progress) { Ok(o) => Some(o), Err(e) => { eprintln!("rpv: legenda: {e}"); None } }
                    };
                    gpu.overlay_dirty = true;
                }
                gpu.draw_video(frame, self.overlay.as_deref())
            } else { gpu.draw_test_pattern(self.bar_x) }
        } else { gpu.draw_test_pattern(self.bar_x) };
        if let Some(path) = self.opts.dump_frame.take() {
            if let Err(e) = gpu.dump_video(&path) { return self.fail(el, e); }
        }
        let took = t0.elapsed();
        if took > Duration::from_millis(50) {
            // The app itself blocked (fence/acquire/present), as opposed to the compositor holding the image.
            eprintln!("rpv: quadro {} ficou {:.1} ms preso no driver", gpu.present_id, took.as_secs_f64() * 1e3);
        }
        match drawn {
            Ok(rows) => {
                if let Some(log) = self.log.as_mut() {
                    for r in rows {
                        if let Err(e) = r.write(log) {
                            return self.fail(el, format!("gravando o log de tempo: {e}"));
                        }
                    }
                }
            }
            Err(e) => return self.fail(el, e),
        }
        self.bar_x = self.bar_x.wrapping_add(step);
        if self.playback.as_ref().is_some_and(|p| p.eof && p.duration().is_some_and(|d| p.audio.clock() >= d.as_secs_f64())) { el.exit(); }
        let started = *self.started.get_or_insert_with(Instant::now);
        if self.opts.duration.is_some_and(|d| started.elapsed() >= d) {
            el.exit();
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let monitor = match &self.opts.monitor {
            None => None,
            Some(want) => match el.available_monitors().find(|m| m.name().is_some_and(|n| n.contains(want.as_str()))) {
                Some(m) => Some(m),
                None => {
                    let names: Vec<String> = el.available_monitors().filter_map(|m| m.name()).collect();
                    return self.fail(el, format!("monitor \"{want}\" não encontrado; disponíveis: {}", names.join(", ")));
                }
            },
        };
        let attrs = Window::default_attributes().with_title("rpv").with_fullscreen(Some(Fullscreen::Borderless(monitor)));
        // Window class / app id "rpv", so compositor rules can target the player (sets X11 WM_CLASS too).
        #[cfg(all(unix, not(target_vendor = "apple")))]
        let attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(attrs, "rpv", "rpv");
        let window = match el.create_window(attrs) {
            Ok(w) => w,
            Err(e) => return self.fail(el, e),
        };
        window.set_cursor_visible(false);
        match gpu::Gpu::new(&window) {
            Ok(g) => {
                eprintln!("rpv: tempo de apresentação via {}", g.mode);
                self.gpu = Some(g);
                if let Some(media) = &mut self.playback {
                    media.audio.pause(true); media.audio.reset(0.0);
                    if let Err(e) = media.advance(0.0) { return self.fail(el, e); }
                                        let resume = self.opts.file.as_deref().map(|path| rpv::controls::load_position(&rpv::controls::state_path(), path)).transpose();
                    match resume {
                        Ok(Some(Some(position))) => {
                            if position.audio_idx >= 0 { if let Err(e) = media.select_audio(position.audio_idx as u32) { eprintln!("rpv: faixa salva: {e}"); } }
                            media.subtitle_index = (position.sub_idx >= 0).then_some(position.sub_idx as u32);
                            if let Err(e) = media.seek(position.seconds) { return self.fail(el, e); }
                            eprintln!("rpv: retomada={:.3}", position.seconds);
                        },
                        Err(e) => eprintln!("rpv: posição anterior indisponível: {e}"), _ => ()
                    }
                    media.audio.pause(false);
                }
            }
            Err(e) => return self.fail(el, e),
        }
        self.window = Some(window);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::CursorMoved { .. } => {
                self.osd.moved(self.epoch.elapsed());
                if let Some(w) = &self.window { w.set_cursor_visible(true); }
            }
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                if let Some(Err(e)) = self.gpu.as_mut().map(|g| g.recreate(size.width, size.height)) {
                    self.fail(el, e);
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => match event.logical_key.as_ref() {
                Key::Named(NamedKey::Escape) | Key::Character("q") => el.exit(),
                Key::Named(NamedKey::Space) | Key::Character("p") => {
                    self.paused = !self.paused;
                    if let Some(media) = &mut self.playback { media.audio.pause(self.paused); }
                    eprintln!("rpv: pausa={}", self.paused);
                }
                Key::Named(NamedKey::ArrowLeft) => self.seek_by(el, -5.0),
                Key::Named(NamedKey::ArrowRight) => self.seek_by(el, 5.0),
                Key::Named(NamedKey::ArrowDown) => self.seek_by(el, -60.0),
                Key::Named(NamedKey::ArrowUp) => self.seek_by(el, 60.0),
                Key::Character("#") => if let Some(p) = &mut self.playback { if let Err(e) = p.cycle_audio() { self.fail(el, e); } },
                Key::Character("j") => if let Some(p) = &mut self.playback { if let Err(e) = p.cycle_subtitle() { self.fail(el, e); } },
                Key::Character("v") => if let Some(p) = &mut self.playback { p.subtitles_visible = !p.subtitles_visible; },
                Key::Character("m") => if let Some(p) = &mut self.playback { p.audio.mute(); },
                Key::Character("9") => if let Some(p) = &mut self.playback { p.audio.volume(-0.05); },
                Key::Character("0") => if let Some(p) = &mut self.playback { p.audio.volume(0.05); },
                Key::Character(">") => self.adjacent(el, 1),
                Key::Character("<") => self.adjacent(el, -1),
                Key::Character("f") => {
                    if let Some(w) = &self.window {
                        w.set_fullscreen(if w.fullscreen().is_some() { None } else { Some(Fullscreen::Borderless(None)) });
                    }
                }
                _ => {}
            },
            WindowEvent::RedrawRequested => self.frame(el),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }
}

fn main() -> ExitCode {
    let mut opts = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("rpv: {e}");
            return ExitCode::from(2);
        }
    };
    if let Some(path) = &opts.file {
        match path.canonicalize() { Ok(path) => opts.file = Some(path), Err(e) => { eprintln!("rpv: {e}"); return ExitCode::FAILURE; } }
    }
    let log = match opts.log_timing.as_deref().map(File::create).transpose() {
        Ok(f) => f.map(BufWriter::new),
        Err(e) => {
            eprintln!("rpv: criando o log de tempo: {e}");
            return ExitCode::from(2);
        }
    };
    let playback = match opts.file.as_deref().map(rpv::playback::Playback::open).transpose() {
        Ok(p) => p, Err(e) => { eprintln!("rpv: {e}"); return ExitCode::FAILURE; }
    };
    let mut app = App { text_renderer: rpv::overlay::TextRenderer::new(playback.as_ref().map_or(&[], |p| p.demux.attachments()), opts.text_font.as_deref()), overlay: None, overlay_key: String::new(), osd: Default::default(), epoch: Instant::now(), paused: false, playback, opts, window: None, gpu: None, log, started: None, bar_x: 0, error: None };
    if let Some(log) = app.log.as_mut()
        && let Err(e) = writeln!(log, "{}", timing::HEADER)
    {
        eprintln!("rpv: gravando o log de tempo: {e}");
        return ExitCode::from(2);
    }
    let result = EventLoop::new().map_err(|e| e.to_string()).and_then(|el| el.run_app(&mut app).map_err(|e| e.to_string()));
    app.save_position();
    app.gpu = None; // drain the GPU before the window goes away
    let flushed = app.log.as_mut().map_or(Ok(()), |l| l.flush());
    match (result, app.error, flushed) {
        (Err(e), _, _) | (_, Some(e), _) => {
            eprintln!("rpv: {e}");
            ExitCode::FAILURE
        }
        (_, _, Err(e)) => {
            eprintln!("rpv: gravando o log de tempo: {e}");
            ExitCode::FAILURE
        }
        _ => ExitCode::SUCCESS,
    }
}
