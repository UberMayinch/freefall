//! Private mode over ext-image-copy-capture on a real Wayland session, with
//! two GTK fixture windows: the target, and another app fullscreen on top of
//! it. Run by `clients/linux/scripts/e2e-wayland-ext.sh` from a desktop whose
//! compositor offers the protocols (COSMIC, Sway 1.12+, labwc 0.20+). Skipped
//! unless FREEFALL_WAYLAND_EXT_LIVE=1, and compiled only on Linux.
//!
//! Only the fixtures' windows are captured; nothing is typed or clicked.

#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use freefall_client_core::backend::Capture;
use freefall_client_core::privacy::{CaptureScope, ProcessProbe, TargetBinding, plan_capture};
use freefall_client_core::protocol::Mode;
use freefall_client_core::session::{Client, ClientConfig};
use freefall_client_core::transport::{Incoming, Transport, mem_pair};
use freefall_linux::ext_wl::{self, ExtCapture, Wayland};
use freefall_linux::proc::ProcProbe;
use serde_json::Value;

fn enabled() -> bool {
    if std::env::var("FREEFALL_WAYLAND_EXT_LIVE").as_deref() == Ok("1") {
        return true;
    }
    eprintln!("skipped: run clients/linux/scripts/e2e-wayland-ext.sh (sets FREEFALL_WAYLAND_EXT_LIVE=1)");
    false
}

fn status(var: &str) -> Value {
    let path = std::env::var(var).unwrap_or_else(|_| panic!("{var} not set"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn binding(var: &str) -> TargetBinding {
    let pid = status(var)["pid"].as_u64().unwrap() as u32;
    TargetBinding {
        pid,
        start_time: ProcProbe.start_time(pid).expect("fixture is running"),
    }
}

fn count(rgb: &[u8], f: impl Fn(&[u8]) -> bool) -> usize {
    rgb.chunks(3).filter(|p| f(p)).count()
}
fn is_red(p: &[u8]) -> bool {
    p[0] > 150 && p[1] < 100 && p[2] < 100
}
fn is_blue(p: &[u8]) -> bool {
    p[0] < 80 && p[1] < 120 && p[2] > 150
}

fn frames_sent(brain: &mut impl Transport) -> usize {
    let mut n = 0;
    while let Ok(Some(m)) = brain.recv(Duration::from_millis(20)) {
        if matches!(m, Incoming::Binary(_)) {
            n += 1;
        }
    }
    n
}

#[test]
fn private_mode_over_ext_image_copy_capture() {
    if !enabled() {
        return;
    }
    assert!(
        ext_wl::available(true) && ext_wl::available(false),
        "this compositor offers no ext-image-copy-capture with window and output sources"
    );
    let target = binding("FREEFALL_FIXTURE_STATUS");
    let other = binding("FREEFALL_OTHER_STATUS");
    assert_ne!(target.pid, other.pid);

    // 1. The other app covers the whole output: a full-screen frame shows it.
    let mut full = ExtCapture::full_screen(Wayland::connect(false).unwrap()).unwrap();
    let bounds = full.display_bounds(1).unwrap();
    let plan = plan_capture(&CaptureScope::FullScreen { display: 1 }, bounds, &full.windows()).unwrap();
    let (canvas, owner) = full.grab_canvas(1, &plan).unwrap();
    assert_eq!(owner, None);
    let red = count(&canvas.rgb, is_red);
    assert!(
        red * 2 > canvas.rgb.len() / 3,
        "the covering app fills the screen: {red} red of {}",
        canvas.rgb.len() / 3
    );

    // 2. The whole client's backends for --private: bound to the target, and
    //    every Private frame is the target's own window, the cover never in it.
    let real = freefall_linux::real_backends(Mode::DryRun, Some("freefall-fixture")).unwrap();
    assert_eq!(real.target, Some(target), "--private resolved to the fixture");
    let wl = Wayland::connect(true).unwrap();
    let titles = {
        let mut a = freefall_linux::atspi_dbus::DbusSource::connect().unwrap();
        freefall_linux::atspi::window_titles(&mut a, target, &ProcProbe).unwrap()
    };
    let mut private = ExtCapture::private(wl, &titles, &["freefall-fixture".to_string()], target)
        .expect("the fixture's window binds");
    let scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "freefall-fixture".into(),
    };
    for i in 0..3 {
        let bounds = private.display_bounds(1).unwrap();
        let plan = plan_capture(&scope, bounds, &private.windows()).unwrap();
        let (canvas, owner) = private.grab_canvas(1, &plan).unwrap();
        assert_eq!(owner, Some(target));
        let (red, blue) = (count(&canvas.rgb, is_red), count(&canvas.rgb, is_blue));
        assert_eq!(red, 0, "frame {i}: no pixel of the covering app");
        assert!(
            blue * 2 > canvas.rgb.len() / 3,
            "frame {i}: the target's own pixels ({blue} blue)"
        );
    }

    // 3. The titles come from the target's own AT-SPI connections only, and
    //    the covering app's name does not bind the target's window.
    assert_eq!(titles, vec!["Freefall Fixture freefall-fixture".to_string()]);
    let wl = Wayland::connect(true).unwrap();
    let err = ExtCapture::private(wl, &titles, &["freefall-other".to_string()], other).err();
    assert!(err.is_some_and(|e| e.contains("no open window")));

    // 4. The session over these backends: frames while the target runs,
    //    none once it is gone, even after the pid could be reused.
    let (client_end, mut brain) = mem_pair();
    let created = r#"{"type":"session.created","id":"e","session":"s_1","ts":1.0,"data":{"session":"s_1","brain":"freefall/0.2"}}"#;
    brain.send_text(created.into()).unwrap();
    let mut cfg = ClientConfig::new(freefall_linux::CLIENT_NAME);
    cfg.scope = scope.clone();
    let mut c = Client::new(cfg, client_end, real.backends);
    c.start(Duration::from_secs(2)).unwrap();
    for i in 0..3 {
        assert_eq!(c.capture_once(), Ok(true), "frame {i} sent");
    }
    assert!(frames_sent(&mut brain) >= 3);
    let pid = status("FREEFALL_FIXTURE_STATUS")["pid"].as_u64().unwrap();
    std::process::Command::new("kill")
        .arg(pid.to_string())
        .status()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while c.capture_once() == Ok(true) {
        assert!(Instant::now() < deadline, "frames kept coming after the target exited");
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = frames_sent(&mut brain);
    for _ in 0..5 {
        assert_ne!(c.capture_once(), Ok(true), "no frame once the target is gone");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        frames_sent(&mut brain),
        0,
        "nothing reached the brain after the target exited"
    );
}
