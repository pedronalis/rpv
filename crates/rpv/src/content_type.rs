//! Marks the player's surface as a game (`wp_content_type_v1`). Hyprland then scans a
//! fullscreen player out directly (`render:direct_scanout = 2`) and keeps VRR when the cursor
//! moves (`cursor:no_break_fs_vrr = 2`): a panel ticking under the window no longer adds a
//! scanout that pushes the next present late.
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{Backend, ObjectId},
    protocol::{
        wl_registry::{self, WlRegistry},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::content_type::v1::client::{
    wp_content_type_manager_v1::WpContentTypeManagerV1,
    wp_content_type_v1::{Type, WpContentTypeV1},
};

/// Holds the hint: dropping it would clear the type on the next commit.
pub struct ContentType {
    _hint: WpContentTypeV1,
    _manager: WpContentTypeManagerV1,
    // The registry's later events (outputs coming and going) land on this queue: it lives
    // as long as the objects on it.
    _queue: EventQueue<State>,
    _connection: Connection,
}

#[derive(Default)]
pub struct State {
    manager: Option<WpContentTypeManagerV1>,
}

/// `None` when the compositor has no content-type protocol.
///
/// # Safety
/// `display` and `surface` are winit's live `wl_display` and the window's `wl_surface`, and
/// the result is dropped before the window.
pub unsafe fn mark_game(
    display: *mut std::ffi::c_void,
    surface: *mut std::ffi::c_void,
) -> Option<ContentType> {
    let backend = unsafe { Backend::from_foreign_display(display.cast()) };
    let connection = Connection::from_backend(backend);
    let mut queue = connection.new_event_queue();
    connection.display().get_registry(&queue.handle(), ());
    let mut state = State::default();
    queue.roundtrip(&mut state).ok()?;
    let manager = state.manager?;
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }.ok()?;
    let surface = WlSurface::from_id(&connection, id).ok()?;
    let hint = manager.get_surface_content_type(&surface, &queue.handle(), ());
    hint.set_content_type(Type::Game);
    connection.flush().ok()?;
    Some(ContentType {
        _hint: hint,
        _manager: manager,
        _queue: queue,
        _connection: connection,
    })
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
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == WpContentTypeManagerV1::interface().name
        {
            state.manager = Some(registry.bind(name, 1, qh, ()));
        }
    }
}

impl Dispatch<WpContentTypeManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &WpContentTypeManagerV1,
        _: <WpContentTypeManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpContentTypeV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &WpContentTypeV1,
        _: <WpContentTypeV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
