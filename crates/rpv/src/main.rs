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
}

fn parse_args() -> Result<Opts, String> {
    let mut opts = Opts { log_timing: None, duration: None, monitor: None, file: None, dump_frame: None };
    let mut test_pattern = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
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
    error: Option<String>,
}

impl App {
    fn fail(&mut self, el: &ActiveEventLoop, e: impl std::fmt::Display) {
        self.error = Some(e.to_string());
        el.exit();
    }

    fn frame(&mut self, el: &ActiveEventLoop) {
        let Some(gpu) = self.gpu.as_mut() else { return };
        let step = (gpu.extent().width / 240).max(1);
        let t0 = Instant::now();
        self.started.get_or_insert_with(Instant::now);
        let drawn = if let Some(media) = self.playback.as_mut() {
            let target = gpu.presentation_target_ns();
            let clock = media.audio.clock();
            let position = clock + target.saturating_sub(rpv_bridge::monotonic_ns()) as f64/1e9;
            if let Err(e) = media.advance(position) { return self.fail(el, e); }
            if let Some(frame) = &media.current {
                gpu.stamp((rpv::playback::seconds(frame.pts, media.time_base)*1e6).round() as i64, target, (position*1e9) as i64, false);
                gpu.draw_video(frame, None)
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
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                if let Some(Err(e)) = self.gpu.as_mut().map(|g| g.recreate(size.width, size.height)) {
                    self.fail(el, e);
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => match event.logical_key.as_ref() {
                Key::Named(NamedKey::Escape) | Key::Character("q") => el.exit(),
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
    let opts = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("rpv: {e}");
            return ExitCode::from(2);
        }
    };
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
    let mut app = App { playback, opts, window: None, gpu: None, log, started: None, bar_x: 0, error: None };
    if let Some(log) = app.log.as_mut()
        && let Err(e) = writeln!(log, "{}", timing::HEADER)
    {
        eprintln!("rpv: gravando o log de tempo: {e}");
        return ExitCode::from(2);
    }
    let result = EventLoop::new().map_err(|e| e.to_string()).and_then(|el| el.run_app(&mut app).map_err(|e| e.to_string()));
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
