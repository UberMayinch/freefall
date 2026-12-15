//! Manual check (not a test): grab frames with the ext-image-copy-capture
//! backend and write them as JPEG. Full screen, or Private mode for --private.
//!   cargo run -p freefall-linux --example ext_grab -- OUT_DIR [--private NAME]
fn main() {
    #[cfg(target_os = "linux")]
    {
        use freefall_client_core::backend::Capture;
        use freefall_client_core::privacy::{CaptureScope, plan_capture};
        use freefall_linux::proc::ProcProbe;
        let args: Vec<String> = std::env::args().skip(1).collect();
        let out = std::path::PathBuf::from(&args[0]);
        std::fs::create_dir_all(&out).unwrap();
        let private = args.iter().position(|a| a == "--private").map(|i| args[i + 1].clone());
        let wl = freefall_linux::ext_wl::Wayland::connect(private.is_some()).unwrap();
        let (mut cap, scope) = match &private {
            None => (
                freefall_linux::ext_wl::ExtCapture::full_screen(wl).unwrap(),
                CaptureScope::FullScreen { display: 1 },
            ),
            Some(name) => {
                use freefall_linux::atspi_dbus::DbusSource;
                let mut a = DbusSource::connect().unwrap();
                let probe = ProcProbe;
                let cands: Vec<_> = a
                    .app_names()
                    .into_iter()
                    .filter_map(|(pid, n)| {
                        let st = freefall_client_core::privacy::ProcessProbe::start_time(&probe, pid)?;
                        let mut names = freefall_linux::proc::names(pid);
                        names.push(n);
                        Some(freefall_linux::target::Candidate {
                            binding: freefall_client_core::privacy::TargetBinding { pid, start_time: st },
                            names,
                        })
                    })
                    .collect();
                let cands = freefall_linux::target::merge(cands);
                let t = freefall_linux::target::resolve(name, &cands).unwrap();
                let titles = freefall_linux::atspi::window_titles(&mut a, t, &probe).unwrap();
                eprintln!("target {t:?}, AT-SPI window titles {titles:?}");
                let names = cands
                    .iter()
                    .find(|c| c.binding == t)
                    .map(|c| c.names.clone())
                    .unwrap_or_default();
                (
                    freefall_linux::ext_wl::ExtCapture::private(wl, &titles, &names, t).unwrap(),
                    CaptureScope::Private {
                        display: 1,
                        binding: t,
                        name: name.clone(),
                    },
                )
            }
        };
        eprintln!("displays {:?}", cap.displays());
        let n: usize = std::env::var("N").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
        for i in 0..n {
            let t0 = std::time::Instant::now();
            let Some(bounds) = cap.display_bounds(1) else {
                eprintln!("frame {i}: no display 1 (capture ended)");
                break;
            };
            let plan = match plan_capture(&scope, bounds, &cap.windows()) {
                Ok(p) => p,
                Err(r) => {
                    eprintln!("frame {i}: refused {r:?}");
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    continue;
                }
            };
            match cap.grab(1, &plan) {
                Ok(f) => {
                    eprintln!(
                        "frame {i}: {}x{} owner {:?} in {:?}",
                        f.width,
                        f.height,
                        f.owner,
                        t0.elapsed()
                    );
                    std::fs::write(out.join(format!("frame{i}.jpg")), &f.jpeg).unwrap();
                }
                Err(e) => eprintln!("frame {i}: error {e}"),
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
}
