//! Read-only output descriptions on an independent Wayland connection.
//! Vulkan WSI owns surface color management; this client never creates its interface.
use crate::hdr_output::{OutputDescription, OutputKey};
use std::{
    collections::HashMap,
    os::fd::{AsFd, AsRawFd},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::{wl_output, wl_registry},
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1 as output, wp_color_manager_v1 as manager,
    wp_image_description_info_v1 as information, wp_image_description_v1 as description,
};

#[derive(Default)]
struct Shared {
    connected: bool,
    color_management: bool,
    outputs: HashMap<u32, OutputDescription>,
}
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub connected: bool,
    pub color_management: bool,
    pub outputs: Vec<OutputDescription>,
}
pub struct Observer {
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
}
impl Observer {
    pub fn start() -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let state_shared = shared.clone();
        let state_stop = stop.clone();
        let _ = std::thread::Builder::new()
            .name("hdr-output".into())
            .spawn(move || {
                if let Ok(connection) = Connection::connect_to_env() {
                    let _ = run(connection, state_shared.clone(), state_stop);
                }
                let mut state = state_shared.lock().unwrap_or_else(|e| e.into_inner());
                state.connected = false;
                state.color_management = false;
                state.outputs.clear();
            });
        Self { shared, stop }
    }
    pub fn snapshot(&self) -> Snapshot {
        let state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        Snapshot {
            connected: state.connected,
            color_management: state.color_management,
            outputs: state.outputs.values().copied().collect(),
        }
    }
    /// IDs are wl_registry global names, as returned by winit's native_id().
    pub fn output(&self, id: u32) -> Option<OutputDescription> {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .outputs
            .get(&id)
            .copied()
    }
}
impl Drop for Observer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
struct Entry {
    wl: wl_output::WlOutput,
    color: Option<output::WpColorManagementOutputV1>,
    description: Option<description::WpImageDescriptionV1>,
    revision: u64,
}
#[derive(Default)]
struct Pending {
    primaries: u16,
    transfer: u16,
    peak: Option<f64>,
    target_peak: Option<f64>,
}
struct Client {
    shared: Arc<Mutex<Shared>>,
    manager: Option<manager::WpColorManagerV1>,
    manager_id: Option<u32>,
    outputs: HashMap<u32, Entry>,
    pending: HashMap<OutputKey, Pending>,
}
impl Client {
    fn attach(&mut self, id: u32, qh: &QueueHandle<Self>) {
        if let Some(manager) = &self.manager
            && let Some(entry) = self.outputs.get_mut(&id)
            && entry.color.is_none()
        {
            let color = manager.get_output(&entry.wl, qh, id);
            entry.color = Some(color);
            self.fetch(id, qh);
        }
    }
    fn fetch(&mut self, id: u32, qh: &QueueHandle<Self>) {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .outputs
            .remove(&id);
        self.pending.retain(|key, _| key.id != id);
        if let Some(entry) = self.outputs.get_mut(&id)
            && let Some(color) = &entry.color
        {
            if let Some(old) = entry.description.take() {
                old.destroy();
            }
            entry.revision = entry.revision.wrapping_add(1);
            let key = OutputKey {
                id,
                revision: entry.revision,
            };
            self.pending.insert(key, Pending::default());
            entry.description = Some(color.get_image_description(qh, key));
        }
    }
    fn current(&self, key: OutputKey) -> bool {
        self.outputs
            .get(&key.id)
            .is_some_and(|entry| entry.revision == key.revision)
    }
}
fn run(
    connection: Connection,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
) -> Result<(), Box<dyn std::error::Error>> {
    shared.lock().unwrap_or_else(|e| e.into_inner()).connected = true;
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    connection.display().get_registry(&qh, ());
    let mut state = Client {
        shared,
        manager: None,
        manager_id: None,
        outputs: HashMap::new(),
        pending: HashMap::new(),
    };
    while !stop.load(Ordering::Acquire) {
        queue.dispatch_pending(&mut state)?;
        queue.flush()?;
        if let Some(guard) = queue.prepare_read() {
            let mut poll = libc::pollfd {
                fd: connection.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // The socket remains owned by the connection; bound cancellation to 100 ms.
            let result = unsafe { libc::poll(&mut poll, 1, 100) };
            if result < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e.into());
                }
            } else if result > 0 {
                guard.read()?;
            }
        }
    }
    Ok(())
}
impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wp_color_manager_v1" && version >= 1 && state.manager.is_none() => {
                // Version 1 includes Ready and all information needed; do not assume v2 Ready2.
                state.manager = Some(registry.bind(name, 1, qh, ()));
                state.manager_id = Some(name);
                state
                    .shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .color_management = true;
                for id in state.outputs.keys().copied().collect::<Vec<_>>() {
                    state.attach(id, qh);
                }
            }
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_output" && state.outputs.len() < 16 => {
                let wl = registry.bind(name, version.min(4), qh, ());
                state.outputs.insert(
                    name,
                    Entry {
                        wl,
                        color: None,
                        description: None,
                        revision: 0,
                    },
                );
                state.attach(name, qh);
            }
            wl_registry::Event::GlobalRemove { name } => {
                if state.manager_id == Some(name) {
                    state
                        .shared
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .outputs
                        .clear();
                    state.pending.clear();
                    for entry in state.outputs.values_mut() {
                        if let Some(d) = entry.description.take() {
                            d.destroy();
                        }
                        if let Some(c) = entry.color.take() {
                            c.destroy();
                        }
                    }
                    if let Some(m) = state.manager.take() {
                        m.destroy();
                    }
                    state.manager_id = None;
                    state
                        .shared
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .color_management = false;
                } else if let Some(entry) = state.outputs.remove(&name) {
                    state
                        .shared
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .outputs
                        .remove(&name);
                    state.pending.retain(|key, _| key.id != name);
                    if let Some(d) = entry.description {
                        d.destroy();
                    }
                    if let Some(c) = entry.color {
                        c.destroy();
                    }
                    if entry.wl.version() >= 3 {
                        entry.wl.release();
                    }
                }
            }
            _ => {}
        }
    }
}
use wayland_client::Proxy;
wayland_client::delegate_noop!(Client:ignore wl_output::WlOutput);
wayland_client::delegate_noop!(Client:ignore manager::WpColorManagerV1);
impl Dispatch<output::WpColorManagementOutputV1, u32> for Client {
    fn event(
        state: &mut Self,
        _: &output::WpColorManagementOutputV1,
        event: output::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let output::Event::ImageDescriptionChanged = event {
            state.fetch(*id, qh);
        }
    }
}
impl Dispatch<description::WpImageDescriptionV1, OutputKey> for Client {
    fn event(
        state: &mut Self,
        object: &description::WpImageDescriptionV1,
        event: description::Event,
        key: &OutputKey,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if !state.current(*key) {
            return;
        }
        match event {
            description::Event::Ready { .. } => {
                object.get_information(qh, *key);
            }
            description::Event::Failed { .. } => {
                state.pending.remove(key);
            }
            _ => {}
        }
    }
}
impl Dispatch<information::WpImageDescriptionInfoV1, OutputKey> for Client {
    fn event(
        state: &mut Self,
        _: &information::WpImageDescriptionInfoV1,
        event: information::Event,
        key: &OutputKey,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !state.current(*key) {
            return;
        }
        let Some(pending) = state.pending.get_mut(key) else {
            return;
        };
        match event {
            information::Event::PrimariesNamed { primaries } => {
                pending.primaries = match primaries {
                    wayland_client::WEnum::Value(manager::Primaries::Bt2020) => 9,
                    wayland_client::WEnum::Value(manager::Primaries::Srgb) => 1,
                    _ => 0,
                };
            }
            information::Event::TfNamed { tf } => {
                pending.transfer = match tf {
                    wayland_client::WEnum::Value(manager::TransferFunction::St2084Pq) => 16,
                    wayland_client::WEnum::Value(manager::TransferFunction::Hlg) => 18,
                    _ => 0,
                };
            }
            information::Event::Luminances { max_lum, .. } => {
                pending.peak = Some(max_lum as f64);
            }
            information::Event::TargetLuminance { max_lum, .. } => {
                pending.target_peak = Some(max_lum as f64);
            }
            information::Event::Done => {
                let pending = state.pending.remove(key).unwrap();
                if let Some(peak_nits) = pending.target_peak.or(pending.peak) {
                    state
                        .shared
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .outputs
                        .insert(
                            key.id,
                            OutputDescription {
                                key: *key,
                                ready: true,
                                primaries: pending.primaries,
                                transfer: pending.transfer,
                                peak_nits,
                            },
                        );
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::net::UnixStream,
        time::{Duration, Instant},
    };
    use wayland_protocols::wp::color_management::v1::server::{
        wp_color_management_output_v1 as sout, wp_color_manager_v1 as sm,
        wp_image_description_info_v1 as si, wp_image_description_v1 as sd,
    };
    use wayland_server::protocol::wl_output as so;
    use wayland_server::{
        Client as Peer, DataInit, Dispatch as ServerDispatch, Display, DisplayHandle,
        GlobalDispatch, New,
    };
    #[derive(Default)]
    struct Server {
        output: Option<sout::WpColorManagementOutputV1>,
        pending: Option<si::WpImageDescriptionInfoV1>,
        peak: u32,
        done: bool,
        failed: bool,
        descriptions: u32,
    }
    impl GlobalDispatch<so::WlOutput, ()> for Server {
        fn bind(
            _: &mut Self,
            _: &DisplayHandle,
            _: &Peer,
            resource: New<so::WlOutput>,
            _: &(),
            init: &mut DataInit<'_, Self>,
        ) {
            init.init(resource, ());
        }
    }
    impl GlobalDispatch<sm::WpColorManagerV1, ()> for Server {
        fn bind(
            _: &mut Self,
            _: &DisplayHandle,
            _: &Peer,
            resource: New<sm::WpColorManagerV1>,
            _: &(),
            init: &mut DataInit<'_, Self>,
        ) {
            let m = init.init(resource, ());
            m.done();
        }
    }
    impl ServerDispatch<so::WlOutput, ()> for Server {
        fn request(
            _: &mut Self,
            _: &Peer,
            _: &so::WlOutput,
            _: so::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
    }
    impl ServerDispatch<sm::WpColorManagerV1, ()> for Server {
        fn request(
            state: &mut Self,
            _: &Peer,
            _: &sm::WpColorManagerV1,
            request: sm::Request,
            _: &(),
            _: &DisplayHandle,
            init: &mut DataInit<'_, Self>,
        ) {
            match request {
                sm::Request::GetOutput { id, .. } => {
                    state.output = Some(init.init(id, ()));
                }
                sm::Request::Destroy => {}
                other => panic!("observer must never modify a surface: {other:?}"),
            }
        }
    }
    impl ServerDispatch<sout::WpColorManagementOutputV1, ()> for Server {
        fn request(
            state: &mut Self,
            _: &Peer,
            _: &sout::WpColorManagementOutputV1,
            request: sout::Request,
            _: &(),
            _: &DisplayHandle,
            init: &mut DataInit<'_, Self>,
        ) {
            if let sout::Request::GetImageDescription { image_description } = request {
                let d = init.init(image_description, ());
                state.descriptions += 1;
                if state.failed {
                    d.failed(sd::Cause::LowVersion, "simulated unsupported output".into());
                } else {
                    d.ready(state.descriptions);
                }
            }
        }
    }
    impl ServerDispatch<sd::WpImageDescriptionV1, ()> for Server {
        fn request(
            state: &mut Self,
            _: &Peer,
            _: &sd::WpImageDescriptionV1,
            request: sd::Request,
            _: &(),
            _: &DisplayHandle,
            init: &mut DataInit<'_, Self>,
        ) {
            if let sd::Request::GetInformation { information } = request {
                let i = init.init(information, ());
                i.primaries_named(sm::Primaries::Bt2020);
                i.tf_named(sm::TransferFunction::St2084Pq);
                i.luminances(0, 10000, 203);
                i.target_luminance(0, state.peak);
                state.pending = Some(i);
            }
        }
    }
    impl ServerDispatch<si::WpImageDescriptionInfoV1, ()> for Server {
        fn request(
            _: &mut Self,
            _: &Peer,
            _: &si::WpImageDescriptionInfoV1,
            _: si::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
    }
    struct Fixture {
        display: Display<Server>,
        server: Server,
        client: Option<std::thread::JoinHandle<()>>,
        shared: Arc<Mutex<Shared>>,
        stop: Arc<AtomicBool>,
        global: wayland_server::backend::GlobalId,
        id: u32,
    }
    impl Fixture {
        fn new(manager_first: bool) -> Self {
            let display = Display::<Server>::new().unwrap();
            let mut handle = display.handle();
            let manager =
                |h: &DisplayHandle| h.create_global::<Server, sm::WpColorManagerV1, _>(3, ());
            if manager_first {
                manager(&handle);
            }
            let global = handle.create_global::<Server, so::WlOutput, _>(4, ());
            // Registry global names are deliberately not wl_proxy IDs.
            let id = if manager_first { 2 } else { 1 };
            if !manager_first {
                manager(&handle);
            }
            let (server_socket, client_socket) = UnixStream::pair().unwrap();
            handle.insert_client(server_socket, Arc::new(())).unwrap();
            let shared = Arc::new(Mutex::new(Shared::default()));
            let stop = Arc::new(AtomicBool::new(false));
            let a = shared.clone();
            let b = stop.clone();
            let client = std::thread::spawn(move || {
                let c = Connection::from_socket(client_socket).unwrap();
                let _ = run(c, a.clone(), b);
                a.lock().unwrap().outputs.clear();
            });
            Self {
                display,
                server: Server {
                    peak: 600,
                    ..Default::default()
                },
                client: Some(client),
                shared,
                stop,
                global,
                id,
            }
        }
        fn pump_until(&mut self, condition: impl Fn(&Self) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                self.display.dispatch_clients(&mut self.server).unwrap();
                if self.server.done
                    && let Some(i) = self.server.pending.take()
                {
                    i.done();
                }
                self.display.flush_clients().unwrap();
                if condition(self) {
                    break;
                }
                assert!(Instant::now() < deadline, "protocol condition timed out");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        fn value(&self) -> Option<OutputDescription> {
            self.shared.lock().unwrap().outputs.get(&self.id).copied()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(t) = self.client.take() {
                t.join().unwrap();
            }
        }
    }
    #[test]
    fn real_wire_requires_information_done_handles_both_global_orders_and_changes() {
        for order in [false, true] {
            let mut f = Fixture::new(order);
            f.pump_until(|f| f.server.pending.is_some());
            assert!(f.value().is_none(), "incomplete description leaked");
            f.server.pending.take().unwrap().done();
            f.pump_until(|f| f.value().is_some());
            let first = f.value().unwrap();
            if let Some(folder) = std::env::var_os("RPV_HDR_WIRE_REPORT_DIR") {
                let path =
                    std::path::PathBuf::from(folder).join(format!("wire-order-{order}-600.json"));
                std::fs::write(path,format!("{{\"id\":{},\"revision\":{},\"primaries\":{},\"transfer\":{},\"peak_nits\":{},\"information_done\":true}}",first.key.id,first.key.revision,first.primaries,first.transfer,first.peak_nits)).unwrap();
            }

            assert_eq!(
                (first.primaries, first.transfer, first.peak_nits),
                (9, 16, 600.0)
            );
            f.server.peak = 1000;
            f.server
                .output
                .as_ref()
                .unwrap()
                .image_description_changed();
            f.pump_until(|f| f.server.pending.is_some());
            assert!(f.value().is_none(), "stale description survived change");
            f.server.pending.take().unwrap().done();
            f.pump_until(|f| f.value().is_some());
            assert_eq!(f.value().unwrap().peak_nits, 1000.0);
            assert!(f.value().unwrap().key.revision > first.key.revision);
            if let Some(folder) = std::env::var_os("RPV_HDR_WIRE_REPORT_DIR") {
                let value = f.value().unwrap();
                let path =
                    std::path::PathBuf::from(folder).join(format!("wire-order-{order}-1000.json"));
                std::fs::write(path,format!("{{\"id\":{},\"revision\":{},\"primaries\":{},\"transfer\":{},\"peak_nits\":{},\"information_done\":true}}",value.key.id,value.key.revision,value.primaries,value.transfer,value.peak_nits)).unwrap();
            }

            f.display.handle().remove_global::<Server>(f.global.clone());
            f.pump_until(|f| f.value().is_none());
        }
    }
    #[test]
    fn failed_descriptions_never_publish_hdr_and_disconnect_clears_outputs() {
        let mut f = Fixture::new(true);
        f.server.failed = true;
        f.pump_until(|f| f.server.descriptions == 1);
        assert!(f.value().is_none());
        f.server.failed = false;
        f.server.done = true;
        f.server
            .output
            .as_ref()
            .unwrap()
            .image_description_changed();
        f.pump_until(|f| f.value().is_some());
        f.stop.store(true, Ordering::Release);
        f.client.take().unwrap().join().unwrap();
        assert!(f.value().is_none());
    }
}
