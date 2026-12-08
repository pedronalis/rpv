//! Files dragged over the window on Wayland, where winit 0.30 does not take drops. The data
//! device rides winit's own connection on a queue of its own, which the player dispatches
//! after winit reads the socket; nothing here blocks on the compositor.
use std::{
    io::Read,
    os::fd::AsFd,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::Backend,
    event_created_child,
    protocol::{
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{DndAction, WlDataDeviceManager},
        wl_data_offer::{self, WlDataOffer},
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};

const URI_LIST: &str = "text/uri-list";
/// A source that has not sent its file list by then is let go: the drop screen does not
/// stay over the player.
const PATIENCE: Duration = Duration::from_secs(5);

/// What the mouse is doing with dragged files.
#[derive(Debug, PartialEq)]
pub enum Drag {
    /// Files are over the window, with what a drop would play once the source has said
    /// which files they are.
    Over(Option<PathBuf>),
    /// They left, or hold nothing the player plays.
    Left,
    /// They were let go over the window: what plays, if anything.
    Dropped(Option<PathBuf>),
}

/// The local paths of a `text/uri-list` (RFC 2483): one URI a line, `#` lines are comments.
/// Only `file:` URIs on this machine count.
pub fn uri_list(text: &[u8]) -> Vec<PathBuf> {
    text.split(|&b| b == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|line| !line.is_empty() && !line.starts_with(b"#"))
        .filter_map(file_path)
        .collect()
}

fn file_path(uri: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let rest = uri.strip_prefix(b"file://")?;
    // An empty host and "localhost" both name this machine.
    let rest = rest.strip_prefix(b"localhost").unwrap_or(rest);
    if !rest.starts_with(b"/") {
        return None;
    }
    let mut path = Vec::with_capacity(rest.len());
    let mut i = 0;
    while i < rest.len() {
        let escaped = (rest[i] == b'%')
            .then(|| rest.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        match escaped {
            Some(byte) => {
                path.push(byte);
                i += 3;
            }
            None => {
                path.push(rest[i]);
                i += 1;
            }
        }
    }
    Some(PathBuf::from(std::ffi::OsString::from_vec(path)))
}

struct Reading {
    /// How many files the list named, and what of them plays (see
    /// [`crate::controls::dropped`]), found on the reading thread: a folder on a sleeping
    /// disk takes its time.
    data: Receiver<(usize, Option<PathBuf>)>,
    asked: Instant,
    /// The dropped offer, finished once its list is read; `None` for the list read while
    /// the files are still over the window.
    dropped: Option<WlDataOffer>,
}

#[derive(Default)]
struct State {
    manager: Option<WlDataDeviceManager>,
    seat: Option<WlSeat>,
    device: Option<WlDataDevice>,
    /// The offer over the window, and whether it carries a file list.
    over: Option<(WlDataOffer, bool)>,
    reading: Vec<Reading>,
    drags: Vec<Drag>,
}

pub struct Drops {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
}

impl Drops {
    /// Listens for drops on winit's connection to `display`.
    ///
    /// # Safety
    /// `display` is the live `wl_display` of winit's event loop, and the result is dropped
    /// before the event loop closes it.
    pub unsafe fn new(display: *mut std::ffi::c_void) -> Self {
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let connection = Connection::from_backend(backend);
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let _ = connection.flush();
        Self {
            connection,
            queue,
            state: State::default(),
        }
    }

    /// What happened since the last call: the events winit read from the socket for this
    /// queue, and the file lists the sources finished sending.
    pub fn poll(&mut self) -> Vec<Drag> {
        if let Err(e) = self.queue.dispatch_pending(&mut self.state) {
            eprintln!("rpv: arrastar: {e}");
        }
        let state = &mut self.state;
        state.reading.retain_mut(|r| {
            let (named, file) = match r.data.try_recv() {
                Ok(answer) => answer,
                Err(TryRecvError::Empty) if r.asked.elapsed() < PATIENCE => return true,
                Err(_) => (0, None),
            };
            match r.dropped.take() {
                Some(offer) => {
                    if named > 0 && offer.version() >= 3 {
                        offer.finish();
                    }
                    offer.destroy();
                    state.drags.push(Drag::Dropped(file));
                }
                // No list while over the window: the drop asks again.
                None if named == 0 => {}
                None => state
                    .drags
                    .push(file.map_or(Drag::Left, |f| Drag::Over(Some(f)))),
            }
            false
        });
        let _ = self.connection.flush();
        std::mem::take(&mut state.drags)
    }
}

impl State {
    /// Asks the source for its file list; the answer comes through a pipe, read on a thread
    /// so the player never waits for the source.
    fn read(&mut self, offer: &WlDataOffer, dropped: bool) {
        let Ok((mut from, to)) = std::io::pipe() else {
            return;
        };
        offer.receive(URI_LIST.into(), to.as_fd());
        // The request carries its own copy of the pipe's end; the source closes it once sent.
        drop(to);
        let (send, data) = std::sync::mpsc::channel();
        // shortcut: a source that never closes the pipe keeps this thread waiting after
        // `PATIENCE` lets its drag go; a nonblocking read only if a source is found doing that.
        let _ = std::thread::Builder::new()
            .name("rpv-arraste".into())
            .spawn(move || {
                let mut list = Vec::new();
                let _ = (&mut from).take(1 << 20).read_to_end(&mut list);
                let paths = uri_list(&list);
                let _ = send.send((paths.len(), crate::controls::dropped_any(&paths)));
            });
        self.reading.push(Reading {
            data,
            asked: Instant::now(),
            dropped: dropped.then(|| offer.clone()),
        });
    }

    /// Lets go of the offer over the window and of the list it was still sending.
    fn forget(&mut self) {
        if let Some((offer, _)) = self.over.take() {
            offer.destroy();
        }
        self.reading.retain(|r| r.dropped.is_some());
    }
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_data_device_manager" if state.manager.is_none() => {
                state.manager = Some(registry.bind(name, version.min(3), qh, ()));
            }
            "wl_seat" if state.seat.is_none() => {
                state.seat = Some(registry.bind(name, 1, qh, ()));
            }
            _ => return,
        }
        if let (Some(manager), Some(seat), None) = (&state.manager, &state.seat, &state.device) {
            state.device = Some(manager.get_data_device(seat, qh, ()));
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter { serial, id, .. } => {
                state.forget();
                let Some(offer) = id else {
                    return;
                };
                let files = offer
                    .data::<AtomicBool>()
                    .is_some_and(|f| f.load(Ordering::Relaxed));
                offer.accept(serial, files.then(|| URI_LIST.into()));
                if files {
                    if offer.version() >= 3 {
                        offer.set_actions(DndAction::Copy, DndAction::Copy);
                    }
                    state.read(&offer, false);
                    state.drags.push(Drag::Over(None));
                }
                state.over = Some((offer, files));
            }
            // A drop ends the drag without a leave of its own on some compositors, and with
            // one on others: only an offer still over the window is left.
            wl_data_device::Event::Leave => {
                if let Some((_, files)) = &state.over {
                    if *files {
                        state.drags.push(Drag::Left);
                    }
                    state.forget();
                }
            }
            wl_data_device::Event::Drop => {
                let Some((offer, files)) = state.over.take() else {
                    return;
                };
                state.reading.retain(|r| r.dropped.is_some());
                if files {
                    state.read(&offer, true);
                } else {
                    offer.destroy();
                }
            }
            // The clipboard's offers come through the same device; the player does not paste.
            wl_data_device::Event::Selection { id: Some(offer) } => offer.destroy(),
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, AtomicBool::new(false)),
    ]);
}

impl Dispatch<WlDataOffer, AtomicBool> for State {
    fn event(
        _: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        files: &AtomicBool,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event
            && mime_type == URI_LIST
        {
            files.store(true, Ordering::Relaxed);
        }
    }
}

impl Dispatch<WlDataDeviceManager, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlDataDeviceManager,
        _: <WlDataDeviceManager as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uri_list_gives_the_local_paths_decoded() {
        let list = b"# from the file manager\r\n\
            file:///media/Backup%20HD/Ao%20Ashi/01%20-%20A%C3%A7%C3%A3o.mkv\r\n\
            file://localhost/home/pedro/Videos\r\n\
            https://example.com/a.mkv\r\n\
            file://other-host/b.mkv\r\n\
            file:///odd/100%/c%zz.mkv\r\n\
            \r\n";
        assert_eq!(
            uri_list(list),
            [
                PathBuf::from("/media/Backup HD/Ao Ashi/01 - Ação.mkv"),
                PathBuf::from("/home/pedro/Videos"),
                PathBuf::from("/odd/100%/c%zz.mkv"),
            ]
        );
        // Bytes that are not UTF-8 stay as they are in the name.
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(
            uri_list(b"file:///a/%FF.mkv")[0].as_os_str().as_bytes(),
            b"/a/\xFF.mkv"
        );
    }
}
