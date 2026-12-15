//! Wayland capture with no portal dialog, over the standard staging
//! protocols: `ext-image-copy-capture-v1` with an output source (full screen)
//! or a foreign-toplevel source (Private mode: the bound window's own
//! buffer), and `ext-foreign-toplevel-list-v1` for the window list. Pure
//! Rust (`wayland-client`'s Rust backend), shm buffers only. The rules are in
//! `ext_capture`.
//!
//! Only the first frame of a capture session is copied at once; after that a
//! compositor may hold a capture until the content changes. So one capture
//! is always outstanding and the newest copied frame is kept: a capture that
//! has not completed means nothing changed since that frame.

use std::fs::File;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

use freefall_client_core::backend::{Capture, Frame};
use freefall_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use freefall_client_core::protocol::DisplayInfo;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as handle, ext_foreign_toplevel_list_v1 as list,
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1 as toplevel_source, ext_image_capture_source_v1 as source,
    ext_output_image_capture_source_manager_v1 as output_source,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1 as frame, ext_image_copy_capture_manager_v1 as copy,
    ext_image_copy_capture_session_v1 as session,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1 as xdg_mgr, zxdg_output_v1 as xdg};

use crate::atspi::WindowFrame;
use crate::ext_capture::{self, Output, Toplevel};
use crate::pixels::{self, Canvas, PixelFormat};
use crate::portal_dbus::RawFrame;

/// The first frame of a session, which the compositor copies at once.
const FIRST_FRAME: Duration = Duration::from_secs(5);
/// How long a grab waits for a pending capture before it reuses the newest
/// frame (the content has not changed since).
const SETTLE: Duration = Duration::from_millis(25);
/// Failed copies in a row before a grab gives up.
const MAX_FAILURES: u32 = 3;

// ------------------------------------------------------------------ state

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameState {
    Pending,
    Ready,
    Failed(u32),
}

#[derive(Default)]
struct SessionState {
    size: Option<[u32; 2]>,
    formats: Vec<u32>,
    /// Bumped by every `done`: the buffer must be made again when it changes.
    constraints: u32,
    stopped: bool,
    frame: Option<FrameState>,
    transform: u32,
}

#[derive(Default)]
pub struct State {
    tops: Vec<(handle::ExtForeignToplevelHandleV1, Toplevel)>,
    outputs: Vec<(wl_output::WlOutput, Output)>,
    /// Events of the current session; older sessions' events are dropped.
    generation: u32,
    session: SessionState,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Outputs plugged in later are not offered: the display list is fixed for a run.
    }
}

macro_rules! no_events {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for State {
            fn event(_: &mut Self, _: &$t, _: <$t as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}
no_events!(
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    copy::ExtImageCopyCaptureManagerV1,
    output_source::ExtOutputImageCaptureSourceManagerV1,
    toplevel_source::ExtForeignToplevelImageCaptureSourceManagerV1,
    source::ExtImageCaptureSourceV1,
    xdg_mgr::ZxdgOutputManagerV1
);

impl Dispatch<list::ExtForeignToplevelListV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &list::ExtForeignToplevelListV1,
        e: list::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let list::Event::Toplevel { toplevel } = e {
            s.tops.push((toplevel, Toplevel::default()));
        }
    }
    event_created_child!(State, list::ExtForeignToplevelListV1, [
        list::EVT_TOPLEVEL_OPCODE => (handle::ExtForeignToplevelHandleV1, ())
    ]);
}

impl Dispatch<handle::ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        s: &mut Self,
        h: &handle::ExtForeignToplevelHandleV1,
        e: handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some((_, t)) = s.tops.iter_mut().find(|(p, _)| p == h) else {
            return;
        };
        match e {
            handle::Event::Identifier { identifier } => t.identifier = identifier,
            handle::Event::AppId { app_id } => t.app_id = app_id,
            handle::Event::Title { title } => t.title = title,
            handle::Event::Closed => t.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for State {
    fn event(
        s: &mut Self,
        _: &wl_output::WlOutput,
        e: wl_output::Event,
        i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some((_, o)) = s.outputs.get_mut(*i) else { return };
        match e {
            wl_output::Event::Mode {
                flags: WEnum::Value(f),
                width,
                height,
                ..
            } if f.contains(wl_output::Mode::Current) => {
                o.mode = Some([width, height]);
            }
            wl_output::Event::Scale { factor } => o.scale = factor,
            wl_output::Event::Name { name } => o.name = name,
            _ => {}
        }
    }
}

impl Dispatch<xdg::ZxdgOutputV1, usize> for State {
    fn event(s: &mut Self, _: &xdg::ZxdgOutputV1, e: xdg::Event, i: &usize, _: &Connection, _: &QueueHandle<Self>) {
        let Some((_, o)) = s.outputs.get_mut(*i) else { return };
        let l = o.logical.get_or_insert([0, 0, 0, 0]);
        match e {
            xdg::Event::LogicalPosition { x, y } => (l[0], l[1]) = (x, y),
            xdg::Event::LogicalSize { width, height } => (l[2], l[3]) = (width, height),
            _ => {}
        }
    }
}

impl Dispatch<session::ExtImageCopyCaptureSessionV1, u32> for State {
    fn event(
        s: &mut Self,
        _: &session::ExtImageCopyCaptureSessionV1,
        e: session::Event,
        generation: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if *generation != s.generation {
            return;
        }
        let st = &mut s.session;
        match e {
            session::Event::BufferSize { width, height } => {
                st.size = Some([width, height]);
                st.formats.clear();
            }
            session::Event::ShmFormat { format } => st.formats.push(u32::from(format)),
            session::Event::Done => st.constraints += 1,
            session::Event::Stopped => st.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<frame::ExtImageCopyCaptureFrameV1, u32> for State {
    fn event(
        s: &mut Self,
        _: &frame::ExtImageCopyCaptureFrameV1,
        e: frame::Event,
        generation: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if *generation != s.generation {
            return;
        }
        match e {
            frame::Event::Transform { transform } => s.session.transform = u32::from(transform),
            frame::Event::Ready => s.session.frame = Some(FrameState::Ready),
            frame::Event::Failed { reason } => s.session.frame = Some(FrameState::Failed(u32::from(reason))),
            _ => {}
        }
    }
}

// ------------------------------------------------------------------ connection

/// The compositor's capture globals, or why this path is not available.
pub struct Wayland {
    queue: EventQueue<State>,
    qh: QueueHandle<State>,
    state: State,
    shm: wl_shm::WlShm,
    copy: copy::ExtImageCopyCaptureManagerV1,
    output_source: Option<output_source::ExtOutputImageCaptureSourceManagerV1>,
    toplevel_source: Option<toplevel_source::ExtForeignToplevelImageCaptureSourceManagerV1>,
    _list: Option<list::ExtForeignToplevelListV1>,
}

fn bind_err(what: &str) -> impl Fn(wayland_client::globals::BindError) -> String + '_ {
    move |e| format!("the compositor has no {what} ({e})")
}

impl Wayland {
    /// Connect and read the outputs and windows. `private` needs the window
    /// list and toplevel sources; full screen needs output sources.
    pub fn connect(private: bool) -> Result<Wayland, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("Wayland: {e}"))?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| format!("Wayland: {e}"))?;
        let qh = queue.handle();
        let mut state = State::default();
        let shm = globals.bind(&qh, 1..=1, ()).map_err(bind_err("wl_shm"))?;
        let copy = globals
            .bind(&qh, 1..=1, ())
            .map_err(bind_err("ext_image_copy_capture_manager_v1"))?;
        let (output_source, toplevel_source, list) = if private {
            (
                None,
                Some(
                    globals
                        .bind(&qh, 1..=1, ())
                        .map_err(bind_err("ext_foreign_toplevel_image_capture_source_manager_v1"))?,
                ),
                Some(
                    globals
                        .bind(&qh, 1..=1, ())
                        .map_err(bind_err("ext_foreign_toplevel_list_v1"))?,
                ),
            )
        } else {
            let src = globals
                .bind(&qh, 1..=1, ())
                .map_err(bind_err("ext_output_image_capture_source_manager_v1"))?;
            bind_outputs(&globals, &qh, &mut state);
            (Some(src), None, None)
        };
        // Two round trips: the globals' first events, then the children they created.
        for _ in 0..2 {
            queue.roundtrip(&mut state).map_err(|e| format!("Wayland: {e}"))?;
        }
        Ok(Wayland {
            queue,
            qh,
            state,
            shm,
            copy,
            output_source,
            toplevel_source,
            _list: list,
        })
    }

    /// Dispatch what has arrived, waiting up to `wait` for more.
    fn pump(&mut self, wait: Duration) -> Result<(), String> {
        let e = |e: &dyn std::fmt::Display| format!("Wayland: {e}");
        self.queue.flush().map_err(|x| e(&x))?;
        self.queue.dispatch_pending(&mut self.state).map_err(|x| e(&x))?;
        if let Some(guard) = self.queue.prepare_read() {
            let ms = wait.as_millis().min(i32::MAX as u128) as i32;
            let fd = guard.connection_fd();
            let mut fds = [rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN)];
            let timeout = rustix::event::Timespec {
                tv_sec: (ms / 1000) as _,
                tv_nsec: ((ms % 1000) * 1_000_000) as _,
            };
            let ready = rustix::event::poll(&mut fds, Some(&timeout)).map_err(|x| e(&x))?;
            if ready > 0 {
                match guard.read() {
                    Ok(_) => {}
                    // Woken without a whole message yet: nothing to dispatch.
                    Err(wayland_client::backend::WaylandError::Io(io))
                        if io.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(x) => return Err(e(&x)),
                }
            }
        }
        self.queue.dispatch_pending(&mut self.state).map_err(|x| e(&x))?;
        Ok(())
    }

    pub fn toplevels(&self) -> Vec<Toplevel> {
        self.state.tops.iter().map(|(_, t)| t.clone()).collect()
    }

    fn outputs(&self) -> Vec<Output> {
        self.state.outputs.iter().map(|(_, o)| o.clone()).collect()
    }
}

fn bind_outputs(globals: &GlobalList, qh: &QueueHandle<State>, state: &mut State) {
    let xdg_mgr: Option<xdg_mgr::ZxdgOutputManagerV1> = globals.bind(qh, 2..=3, ()).ok();
    let mut outs: Vec<_> = globals
        .contents()
        .clone_list()
        .into_iter()
        .filter(|g| g.interface == "wl_output")
        .collect();
    outs.sort_by_key(|g| g.name);
    for (i, g) in outs.into_iter().enumerate() {
        let o: wl_output::WlOutput = globals.registry().bind(g.name, g.version.min(4), qh, i);
        if let Some(m) = &xdg_mgr {
            m.get_xdg_output(&o, qh, i);
        }
        state.outputs.push((
            o,
            Output {
                scale: 1,
                ..Default::default()
            },
        ));
    }
}

// ------------------------------------------------------------------ one capture session

struct ShmBuffer {
    file: File,
    pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
    size: [u32; 2],
    stride: usize,
    format: PixelFormat,
    constraints: u32,
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Key {
    Output(usize),
    Window(String),
}

struct Stream {
    key: Key,
    _source: source::ExtImageCaptureSourceV1,
    session: session::ExtImageCopyCaptureSessionV1,
    buffer: Option<ShmBuffer>,
    frame: Option<frame::ExtImageCopyCaptureFrameV1>,
    latest: Option<RawFrame>,
    /// The constraints a `buffer_constraints` failure was against.
    stale: Option<u32>,
    failures: u32,
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(f) = self.frame.take() {
            f.destroy();
        }
        self.session.destroy();
    }
}

fn shm_buffer(wl: &Wayland) -> Result<ShmBuffer, String> {
    let st = &wl.state.session;
    let size = st.size.ok_or("the compositor sent no buffer size")?;
    let (code, format) = ext_capture::shm_layout(&st.formats)
        .ok_or_else(|| format!("no 8-bit RGB shm format offered ({:x?})", st.formats))?;
    let format_enum = wl_shm::Format::try_from(code).map_err(|_| format!("unknown shm format {code:x}"))?;
    let stride = size[0] as usize * 4;
    let len = stride * size[1] as usize;
    if size[0] == 0 || size[1] == 0 || len > i32::MAX as usize {
        return Err(format!("bad buffer size {}x{}", size[0], size[1]));
    }
    let fd = rustix::fs::memfd_create("freefall-capture", rustix::fs::MemfdFlags::CLOEXEC)
        .map_err(|e| format!("memfd: {e}"))?;
    let file = File::from(fd);
    file.set_len(len as u64).map_err(|e| format!("memfd: {e}"))?;
    let pool = wl.shm.create_pool(file.as_fd(), len as i32, &wl.qh, ());
    let buffer = pool.create_buffer(
        0,
        size[0] as i32,
        size[1] as i32,
        stride as i32,
        format_enum,
        &wl.qh,
        (),
    );
    Ok(ShmBuffer {
        file,
        pool,
        buffer,
        size,
        stride,
        format,
        constraints: st.constraints,
    })
}

impl Stream {
    fn start(wl: &mut Wayland, key: Key, src: source::ExtImageCaptureSourceV1) -> Stream {
        wl.state.generation += 1;
        wl.state.session = SessionState::default();
        let session = wl
            .copy
            .create_session(&src, copy::Options::PaintCursors, &wl.qh, wl.state.generation);
        Stream {
            key,
            _source: src,
            session,
            buffer: None,
            frame: None,
            latest: None,
            stale: None,
            failures: 0,
        }
    }

    /// Ask for the next copy into the buffer (made again when the constraints
    /// changed). After a `buffer_constraints` failure, waits for new ones.
    fn request(&mut self, wl: &mut Wayland) -> Result<(), String> {
        let current = wl.state.session.constraints;
        if current == 0 || self.stale == Some(current) {
            return Ok(());
        }
        if self.buffer.as_ref().is_none_or(|b| b.constraints != current) {
            self.buffer = Some(shm_buffer(wl)?);
        }
        let b = self.buffer.as_ref().ok_or("no buffer")?;
        let f = self.session.create_frame(&wl.qh, wl.state.generation);
        f.attach_buffer(&b.buffer);
        f.damage_buffer(0, 0, b.size[0] as i32, b.size[1] as i32);
        f.capture();
        wl.state.session.frame = Some(FrameState::Pending);
        self.frame = Some(f);
        Ok(())
    }

    /// Copy out a completed frame and ask for the next one.
    fn take_ready(&mut self, wl: &mut Wayland) -> Result<(), String> {
        if let Some(f) = self.frame.take() {
            f.destroy();
        }
        wl.state.session.frame = None;
        if wl.state.session.transform != 0 {
            return Err(format!(
                "rotated or flipped capture (transform {}) is not supported yet",
                wl.state.session.transform
            ));
        }
        let b = self.buffer.as_ref().ok_or("no buffer")?;
        let mut data = vec![0u8; b.stride * b.size[1] as usize];
        b.file
            .read_exact_at(&mut data, 0)
            .map_err(|e| format!("read frame: {e}"))?;
        self.latest = Some(RawFrame {
            width: b.size[0],
            height: b.size[1],
            stride: b.stride,
            format: b.format,
            data,
        });
        self.failures = 0;
        self.request(wl)
    }

    /// The newest frame: waits up to `wait` for the first one; after that one
    /// capture stays outstanding, and a grab waits `SETTLE` for it before
    /// returning the newest completed copy.
    fn latest(&mut self, wl: &mut Wayland, wait: Duration) -> Result<RawFrame, String> {
        let deadline = Instant::now() + wait;
        let mut settled = false;
        loop {
            if wl.state.session.stopped {
                return Err("the compositor stopped the capture (the source is gone)".into());
            }
            match wl.state.session.frame {
                Some(FrameState::Ready) => self.take_ready(wl)?,
                Some(FrameState::Failed(reason)) => {
                    if let Some(f) = self.frame.take() {
                        f.destroy();
                    }
                    wl.state.session.frame = None;
                    match reason {
                        2 => return Err("the compositor stopped the capture (the source is gone)".into()),
                        // buffer_constraints: wait for the new constraints, then make a new buffer.
                        1 => self.stale = Some(wl.state.session.constraints),
                        _ => {}
                    }
                    self.failures += 1;
                    if self.failures >= MAX_FAILURES {
                        return Err(format!("{} captures failed in a row (reason {reason})", self.failures));
                    }
                }
                Some(FrameState::Pending) => {}
                None => self.request(wl)?,
            }
            if let Some(f) = &self.latest {
                if settled {
                    // Still pending: nothing changed since the newest frame.
                    return Ok(f.clone());
                }
                settled = true;
                wl.pump(SETTLE)?;
                continue;
            }
            let now = Instant::now();
            if now >= deadline {
                return Err("no frame from the compositor yet".into());
            }
            wl.pump(deadline - now)?;
        }
    }
}

// ------------------------------------------------------------------ the core's Capture

/// Full screen: every output, display ids in `ext_capture::order_outputs`
/// order. Private mode: the bound window's own buffer, as display 1 placed
/// where the window's corner is in the app's AT-SPI coordinates
/// (`ext_capture::content_origin`), so element rects land on the frame.
pub struct ExtCapture {
    wl: Wayland,
    outputs: Vec<(usize, Output)>,
    /// Private mode: the window bound at start and the target it belongs to.
    bound: Option<(Toplevel, TargetBinding)>,
    stream: Option<Stream>,
    /// Set once the binding broke: no frame is sent for the rest of the run.
    broken: Option<String>,
    /// Private mode: display 1's origin (see the struct's doc).
    origin: [f64; 2],
}

impl ExtCapture {
    pub fn full_screen(wl: Wayland) -> Result<ExtCapture, String> {
        let mut outputs: Vec<(usize, Output)> = wl.outputs().into_iter().enumerate().collect();
        outputs.retain(|(_, o)| o.bounds().is_some());
        let mut sorted: Vec<Output> = outputs.iter().map(|(_, o)| o.clone()).collect();
        ext_capture::order_outputs(&mut sorted);
        let outputs: Vec<(usize, Output)> = sorted
            .into_iter()
            .filter_map(|o| outputs.iter().find(|(_, x)| *x == o).cloned())
            .collect();
        if outputs.is_empty() {
            return Err("the compositor listed no outputs".into());
        }
        Ok(ExtCapture {
            wl,
            outputs,
            bound: None,
            stream: None,
            broken: None,
            origin: [0.0, 0.0],
        })
    }

    /// Bind the target's one window (`ext_capture::pick_toplevel`) among the
    /// target's own AT-SPI windows `frames`, and wait for its first frame.
    pub fn private(
        wl: Wayland,
        frames: &[WindowFrame],
        names: &[String],
        target: TargetBinding,
    ) -> Result<ExtCapture, String> {
        let tops = wl.toplevels();
        let titles: Vec<String> = frames.iter().map(|f| f.title.clone()).collect();
        let window = ext_capture::pick_toplevel(&tops, &titles, names)?.clone();
        let atspi_size = frames
            .iter()
            .find(|f| f.title == window.title.trim())
            .and_then(|f| f.size);
        let mut c = ExtCapture {
            wl,
            outputs: Vec::new(),
            bound: Some((window, target)),
            stream: None,
            broken: None,
            origin: [0.0, 0.0],
        };
        let first = c.frame(1, FIRST_FRAME)?;
        if let Some(size) = atspi_size {
            c.origin = ext_capture::content_origin(size, [first.width, first.height]);
        }
        Ok(c)
    }

    fn handle_of(&self, identifier: &str) -> Option<handle::ExtForeignToplevelHandleV1> {
        self.wl
            .state
            .tops
            .iter()
            .find(|(_, t)| t.identifier == identifier && !t.closed)
            .map(|(h, _)| h.clone())
    }

    fn frame(&mut self, display: u32, wait: Duration) -> Result<RawFrame, String> {
        if let Some(why) = &self.broken {
            return Err(why.clone());
        }
        self.wl.pump(Duration::ZERO)?;
        let key = match &self.bound {
            Some((window, _)) => {
                if let Err(why) = ext_capture::still_bound(&self.wl.toplevels(), window) {
                    self.stream = None;
                    self.broken = Some(why.clone());
                    return Err(why);
                }
                Key::Window(window.identifier.clone())
            }
            None => Key::Output(self.output_index(display).ok_or("no such display")?),
        };
        if self.stream.as_ref().is_none_or(|s| s.key != key) {
            self.stream = None;
            let src = match &key {
                Key::Output(i) => {
                    let o = &self.wl.state.outputs.get(*i).ok_or("no such output")?.0;
                    let m = self.wl.output_source.as_ref().ok_or("no output capture source")?;
                    m.create_source(o, &self.wl.qh, ())
                }
                Key::Window(id) => {
                    let h = self.handle_of(id).ok_or("the target window is gone")?;
                    let m = self.wl.toplevel_source.as_ref().ok_or("no window capture source")?;
                    m.create_source(&h, &self.wl.qh, ())
                }
            };
            self.stream = Some(Stream::start(&mut self.wl, key, src));
        }
        let stream = self.stream.as_mut().ok_or("no stream")?;
        let result = stream.latest(&mut self.wl, wait);
        // In Private mode the source going away ends the run's capture.
        if let (Err(why), Some(_)) = (&result, &self.bound) {
            if self.wl.state.session.stopped {
                self.stream = None;
                self.broken = Some(why.clone());
            }
        }
        // Check again after the events that arrived while waiting.
        if let Some((window, _)) = &self.bound {
            if let Err(why) = ext_capture::still_bound(&self.wl.toplevels(), window) {
                self.stream = None;
                self.broken = Some(why.clone());
                return Err(why);
            }
        }
        result
    }

    fn output_index(&self, display: u32) -> Option<usize> {
        let i = (display as usize).checked_sub(1)?;
        self.outputs.get(i).map(|(idx, _)| *idx)
    }

    fn window_size(&self) -> Option<[u32; 2]> {
        let s = self.stream.as_ref()?.latest.as_ref()?;
        Some([s.width, s.height])
    }
}

impl Capture for ExtCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        if self.bound.is_some() {
            return match self.window_size() {
                Some([w, h]) if self.broken.is_none() => vec![DisplayInfo {
                    id: 1,
                    width_pt: w as f64,
                    height_pt: h as f64,
                    scale: 1.0,
                    origin: self.origin,
                }],
                _ => Vec::new(),
            };
        }
        self.outputs
            .iter()
            .enumerate()
            .filter_map(|(i, (_, o))| {
                let b = o.bounds()?;
                let px = o.mode.map(|m| m[0] as f64).unwrap_or(b[2]);
                Some(DisplayInfo {
                    id: i as u32 + 1,
                    width_pt: b[2],
                    height_pt: b[3],
                    scale: px / b[2],
                    origin: [b[0], b[1]],
                })
            })
            .collect()
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        if self.bound.is_some() {
            let [w, h] = self.window_size()?;
            let [x, y] = self.origin;
            return (display == 1 && self.broken.is_none()).then_some([x, y, w as f64, h as f64]);
        }
        let i = (display as usize).checked_sub(1)?;
        self.outputs.get(i)?.1.bounds()
    }

    fn windows(&self) -> Vec<WindowInfo> {
        match (&self.bound, self.window_size()) {
            (Some((window, target)), Some([w, h]))
                if self.broken.is_none() && ext_capture::still_bound(&self.wl.toplevels(), window).is_ok() =>
            {
                vec![WindowInfo {
                    owner: *target,
                    rect: [self.origin[0], self.origin[1], w as f64, h as f64],
                    on_screen: true,
                }]
            }
            _ => Vec::new(),
        }
    }

    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let (canvas, owner) = self.grab_canvas(display, plan)?;
        let canvas = canvas.fit_width(pixels::MAX_FRAME_WIDTH);
        Ok(Frame {
            jpeg: canvas.jpeg(pixels::JPEG_QUALITY)?,
            width: canvas.width,
            height: canvas.height,
            owner,
        })
    }
}

impl ExtCapture {
    /// The frame `grab` encodes, before downscaling (tests read its pixels).
    pub fn grab_canvas(&mut self, display: u32, plan: &CapturePlan) -> Result<(Canvas, Option<TargetBinding>), String> {
        let private = self.bound.as_ref().map(|(_, t)| *t);
        let owner = match (plan.keep.is_some(), private) {
            (false, None) => None,
            (true, Some(t)) => Some(t),
            (true, None) => return Err("Private mode without a bound window".into()),
            (false, Some(_)) => return Err("a full-screen frame from a Private-mode capture".into()),
        };
        let bounds = self.display_bounds(display).ok_or("unknown display")?;
        let f = self.frame(display, FIRST_FRAME)?;
        let rgb = pixels::to_rgb(&f.data, f.width, f.height, f.stride, f.format)?;
        let region = [
            plan.region[0] - bounds[0],
            plan.region[1] - bounds[1],
            plan.region[2],
            plan.region[3],
        ];
        let r = pixels::to_canvas(region, [0.0, 0.0, bounds[2], bounds[3]], [f.width, f.height]);
        let mut canvas = Canvas::black(r[2].max(1) as u32, r[3].max(1) as u32);
        canvas.paste(&rgb, f.width, f.height, -r[0], -r[1], [0, 0, r[2], r[3]]);
        Ok((canvas, owner))
    }
}

/// Does this compositor offer dialog-free capture for this kind of run?
pub fn available(private: bool) -> bool {
    let Ok(conn) = Connection::connect_to_env() else {
        return false;
    };
    let Ok((globals, _queue)) = registry_queue_init::<State>(&conn) else {
        return false;
    };
    let has = |name: &str| globals.contents().with_list(|l| l.iter().any(|g| g.interface == name));
    has("ext_image_copy_capture_manager_v1")
        && has("wl_shm")
        && if private {
            has("ext_foreign_toplevel_image_capture_source_manager_v1") && has("ext_foreign_toplevel_list_v1")
        } else {
            has("ext_output_image_capture_source_manager_v1")
        }
}
