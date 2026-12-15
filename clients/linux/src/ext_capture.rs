//! Rules for capture over the standard Wayland image-capture protocols, with no
//! portal dialog: `ext-image-copy-capture-v1` with an output source (full
//! screen) or a foreign-toplevel source (Private mode), and the window list
//! from `ext-foreign-toplevel-list-v1`. Pure, so they are tested on any OS.
//! The Wayland client is in `ext_wl` (Linux only).
//!
//! Private mode copies the bound window's own buffer, never a crop of the
//! screen, so a window lying on top of it can not show. The window list names
//! no process, so the window is matched to the target `--private` resolved
//! (pid plus start time): its title must be the title of one of the target's
//! own windows as AT-SPI reports them over the target's own connections, and
//! its `app_id` must belong to the app (`app_id_matches`). Both must hold, and
//! exactly one window may match. From then on the binding is the
//! window's identifier, which the compositor never reuses for another window.
//! The name the user typed is never matched against titles.

use crate::pixels::PixelFormat;

/// Capture through these protocols unless `FREEFALL_WAYLAND_CAPTURE=portal`.
pub fn wanted(env: &dyn Fn(&str) -> Option<String>) -> bool {
    !env("FREEFALL_WAYLAND_CAPTURE").is_some_and(|v| v.trim().eq_ignore_ascii_case("portal"))
}

/// `wl_shm.format` codes. 0 and 1 are the two formats every compositor must
/// support for `wl_shm` buffers; the rest are DRM fourcc codes.
pub const SHM_ARGB8888: u32 = 0;
pub const SHM_XRGB8888: u32 = 1;
/// 'AB24' and 'XB24': bytes R, G, B, A/X in memory. COSMIC offers only these
/// (and 10-bit ones) for image-copy capture.
pub const SHM_ABGR8888: u32 = 0x3432_4241;
pub const SHM_XBGR8888: u32 = 0x3432_4258;

/// The first 8-bit RGB layout the session offers, and how to read it.
pub fn shm_layout(offered: &[u32]) -> Option<(u32, PixelFormat)> {
    [
        (SHM_XRGB8888, PixelFormat::BGRX),
        (SHM_ARGB8888, PixelFormat::BGRX),
        (SHM_XBGR8888, PixelFormat::RGBX),
        (SHM_ABGR8888, PixelFormat::RGBX),
    ]
    .into_iter()
    .find(|(code, _)| offered.contains(code))
}

/// One entry of `ext-foreign-toplevel-list-v1`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Toplevel {
    /// Stable for the window's lifetime, never reused for another window.
    pub identifier: String,
    pub app_id: String,
    /// Shown in errors only; never used to bind.
    pub title: String,
    pub closed: bool,
}

/// Words too common in app ids and process names to tell apps apart.
const GENERIC: [&str; 16] = [
    "org", "com", "net", "io", "dev", "app", "apps", "www", "github", "gnome", "kde", "desktop", "browser", "stable",
    "beta", "bin",
];

fn alnum_lower(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The distinctive words of an app id: the whole id and each part between
/// `.`, `-`, `_` or spaces, letters and digits only, lowercased, with generic
/// words and words under 3 letters left out.
fn words(app_id: &str) -> Vec<String> {
    let mut out = vec![alnum_lower(app_id)];
    out.extend(app_id.split(['.', '-', '_', ' ']).map(alnum_lower));
    out.retain(|w| w.len() >= 3 && !GENERIC.contains(&w.as_str()));
    out.sort();
    out.dedup();
    out
}

/// Does the window's app id belong to an app with one of these names? A
/// whole name (letters and digits, lowercased) must equal the app id or one
/// of its distinctive words: "Brave-browser" and "brave", "org.gnome.TextEditor"
/// and "Text Editor" match; "freefall-fixture" and "freefall-other" do not,
/// nor does any generic word ("org", "gnome", "browser").
pub fn app_id_matches(app_id: &str, names: &[String]) -> bool {
    let ids = words(app_id);
    names.iter().any(|n| {
        let n = alnum_lower(n);
        n.len() >= 3 && !GENERIC.contains(&n.as_str()) && ids.contains(&n)
    })
}

/// The one open window of the target. Two signals must agree, since the
/// window list names no process: the window's title is one of the target's
/// own window titles (`atspi::window_titles`, read over the target's own
/// connections), and its app id belongs to the app (`app_id_matches` against
/// what the user typed and the target's process and AT-SPI names). Anything
/// but exactly one such window is refused. The name the user typed is never
/// matched against titles.
pub fn pick_toplevel<'a>(tops: &'a [Toplevel], titles: &[String], names: &[String]) -> Result<&'a Toplevel, String> {
    if titles.is_empty() {
        return Err("the app reports no window over AT-SPI, so its window can not be told apart".into());
    }
    let hits: Vec<&Toplevel> = tops
        .iter()
        .filter(|t| !t.closed && !t.title.trim().is_empty() && titles.iter().any(|x| x == t.title.trim()))
        .filter(|t| app_id_matches(&t.app_id, names))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "no open window has both one of the app's window titles ({}) and an app id of {} (open app ids: {})",
            quoted(titles.iter().map(String::as_str)),
            quoted(names.iter().map(String::as_str)),
            app_ids(tops)
        )),
        many => Err(format!(
            "{} open windows of the app carry the same title ({}); Private mode needs exactly one",
            many.len(),
            quoted(many.iter().map(|t| t.title.as_str()))
        )),
    }
}

fn quoted<'a>(items: impl Iterator<Item = &'a str>) -> String {
    items.map(|t| format!("{t:?}")).collect::<Vec<_>>().join(", ")
}

fn app_ids(tops: &[Toplevel]) -> String {
    let mut ids: Vec<&str> = tops
        .iter()
        .filter(|t| !t.closed && !t.app_id.is_empty())
        .map(|t| t.app_id.as_str())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() { "none".into() } else { ids.join(", ") }
}

/// Where the captured window's top-left corner is in the app's own AT-SPI
/// coordinates, from the size AT-SPI reports for that window (`atspi`) and
/// the size of the captured buffer. A capture holds the window's geometry:
/// - GTK draws its shadow inside the surface, so AT-SPI's frame is larger by
///   the shadow on each side, and (0, 0) of the capture is (s, s) there;
/// - a server-side title bar and border are in the capture but not in AT-SPI,
///   so (0, 0) of the capture is (-border, -title bar) there.
///
/// Margins are taken as even left and right (and top and bottom for a
/// shadow). Sizes that differ by more than a decoration could (a scaled
/// buffer) give no offset rather than a guess.
pub fn content_origin(atspi: [i32; 2], capture: [u32; 2]) -> [f64; 2] {
    let dw = atspi[0] as f64 - capture[0] as f64;
    let dh = atspi[1] as f64 - capture[1] as f64;
    if dw.abs() > MAX_DECORATION || dh.abs() > MAX_DECORATION {
        return [0.0, 0.0];
    }
    let x = (dw / 2.0).round();
    let y = if dh >= 0.0 { (dh / 2.0).round() } else { dh - x };
    [x, y]
}

/// The most a shadow, border and title bar together add to a window, in points.
const MAX_DECORATION: f64 = 160.0;

/// Is the bound window still the one we bound? It must be open, and its
/// `app_id` must not have changed since (a window can change it).
pub fn still_bound(tops: &[Toplevel], bound: &Toplevel) -> Result<(), String> {
    match tops.iter().find(|t| t.identifier == bound.identifier) {
        None => Err("the target window is gone".into()),
        Some(t) if t.closed => Err("the target window closed".into()),
        Some(t) if t.app_id != bound.app_id => Err(format!(
            "the target window's app id changed from {} to {}",
            bound.app_id, t.app_id
        )),
        Some(_) => Ok(()),
    }
}

/// One output, as `wl_output` and `xdg_output` describe it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Output {
    pub name: String,
    /// Logical position and size (xdg_output), in compositor points.
    pub logical: Option<[i32; 4]>,
    /// Current mode in pixels and the integer scale (wl_output), the fallback
    /// when there is no xdg_output.
    pub mode: Option<[i32; 2]>,
    pub scale: i32,
}

impl Output {
    /// `[x, y, w, h]` in points.
    pub fn bounds(&self) -> Option<[f64; 4]> {
        if let Some([x, y, w, h]) = self.logical.filter(|l| l[2] > 0 && l[3] > 0) {
            return Some([x as f64, y as f64, w as f64, h as f64]);
        }
        let [w, h] = self.mode.filter(|m| m[0] > 0 && m[1] > 0)?;
        let s = self.scale.max(1) as f64;
        Some([0.0, 0.0, w as f64 / s, h as f64 / s])
    }
}

/// Display ids are 1-based positions in the output list, ordered left to
/// right then top to bottom so display 1 is the same every run.
pub fn order_outputs(outputs: &mut [Output]) {
    outputs.sort_by(|a, b| {
        let (pa, pb) = (a.bounds().unwrap_or_default(), b.bounds().unwrap_or_default());
        pa[0]
            .total_cmp(&pb[0])
            .then(pa[1].total_cmp(&pb[1]))
            .then(a.name.cmp(&b.name))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn top(id: &str, app_id: &str, title: &str) -> Toplevel {
        Toplevel {
            identifier: id.into(),
            app_id: app_id.into(),
            title: title.into(),
            closed: false,
        }
    }

    #[test]
    fn the_portal_can_be_kept() {
        assert!(wanted(&|_| None));
        assert!(wanted(&|_| Some("ext".into())));
        assert!(!wanted(&|_| Some("portal".into())));
        assert!(!wanted(&|_| Some(" Portal ".into())));
    }

    #[test]
    fn picks_the_first_8_bit_rgb_layout() {
        assert_eq!(
            shm_layout(&[SHM_ARGB8888, SHM_XRGB8888]),
            Some((SHM_XRGB8888, PixelFormat::BGRX))
        );
        // COSMIC: only AB24, XB24 and 10-bit formats.
        let cosmic = [0x3432_4241, 0x3432_4258, 0x3033_4241, 0x3033_4258];
        assert_eq!(shm_layout(&cosmic), Some((SHM_XBGR8888, PixelFormat::RGBX)));
        assert_eq!(shm_layout(&[SHM_ABGR8888]), Some((SHM_ABGR8888, PixelFormat::RGBX)));
        assert_eq!(shm_layout(&[0x3033_4241]), None, "10-bit only is refused");
        assert_eq!(shm_layout(&[]), None);
        // Bytes R, G, B, X read back as RGB.
        let rgb = crate::pixels::to_rgb(&[10, 20, 30, 255], 1, 1, 4, PixelFormat::RGBX).unwrap();
        assert_eq!(rgb, vec![10, 20, 30]);
    }

    #[test]
    fn app_ids_match_app_names_by_distinctive_words() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(app_id_matches("Brave-browser", &n(&["brave"])));
        assert!(app_id_matches("org.gnome.TextEditor", &n(&["Text Editor"])));
        assert!(app_id_matches("org.gnome.TextEditor", &n(&["texteditor"])));
        assert!(app_id_matches(
            "org.wezfurlong.wezterm",
            &n(&["wezterm-gui", "wezterm"])
        ));
        assert!(app_id_matches("freefall-fixture", &n(&["python3", "freefall-fixture"])));
        // A name must match whole: a shared word is not enough.
        assert!(!app_id_matches("freefall-fixture", &n(&["freefall-other", "python3"])));
        assert!(!app_id_matches("org.wezfurlong.wezterm", &n(&["wezterm-gui"])));
        // Generic or short words never match on their own.
        assert!(!app_id_matches("org.gnome.Nautilus", &n(&["gnome-text-editor"])));
        assert!(!app_id_matches("com.example.App", &n(&["org", "com", "app"])));
        assert!(!app_id_matches("org.kde.konsole", &n(&["kde"])));
        assert!(!app_id_matches("Brave-browser", &n(&["firefox", "browser"])));
        assert!(!app_id_matches("", &n(&["brave"])));
        assert!(!app_id_matches("Brave-browser", &[]));
    }

    #[test]
    fn binds_only_when_title_and_app_id_both_belong_to_the_target() {
        let tops = vec![
            top("a", "org.gnome.TextEditor", "notes.txt"),
            top("b", "Brave-browser", "Chat - Signal"),
            top("c", "org.wezfurlong.wezterm", "zsh"),
        ];
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let b = pick_toplevel(&tops, &t(&["Chat - Signal"]), &t(&["brave"])).unwrap();
        assert_eq!(b.identifier, "b");
        let a = pick_toplevel(&tops, &t(&["notes.txt"]), &t(&["gnome-text-editor", "Text Editor"])).unwrap();
        assert_eq!(a.identifier, "a");
        // The target's window is not open, and a decoy carries its title with
        // another app id: refused.
        let err = pick_toplevel(&tops, &t(&["Chat - Signal"]), &t(&["signal-desktop", "Signal"])).unwrap_err();
        assert!(err.contains("no open window") && err.contains("Brave-browser"), "{err}");
        // A matching app id with a title the target does not report: refused.
        assert!(pick_toplevel(&tops, &t(&["other tab"]), &t(&["brave"])).is_err());
        // The name the user typed never matches a title, nor does part of a title.
        assert!(pick_toplevel(&tops, &t(&["Chat"]), &t(&["brave"])).is_err());
        // An app that reports no window over AT-SPI is refused.
        assert!(
            pick_toplevel(&tops, &[], &t(&["wezterm"]))
                .unwrap_err()
                .contains("AT-SPI")
        );
        // Blank titles never match.
        let blank = vec![top("x", "someapp", "")];
        assert!(pick_toplevel(&blank, &t(&[""]), &t(&["someapp"])).is_err());
    }

    #[test]
    fn two_windows_of_the_app_with_the_same_title_are_refused() {
        let mut tops = vec![
            top("a", "org.wezfurlong.wezterm", "zsh"),
            top("b", "com.mitchellh.ghostty", "zsh"),
        ];
        let zsh = vec!["zsh".to_string()];
        let names = vec!["wezterm-gui".to_string(), "wezterm".to_string()];
        assert_eq!(pick_toplevel(&tops, &zsh, &names).unwrap().identifier, "a");
        tops[1].app_id = "org.wezfurlong.wezterm".into();
        let err = pick_toplevel(&tops, &zsh, &names).unwrap_err();
        assert!(err.contains("2 open windows") && err.contains("exactly one"), "{err}");
        tops[1].closed = true;
        assert_eq!(pick_toplevel(&tops, &zsh, &names).unwrap().identifier, "a");
    }

    #[test]
    fn the_binding_breaks_when_the_window_closes_or_changes_app_id() {
        let bound = top("a", "org.example.App", "x");
        let mut tops = vec![bound.clone(), top("b", "other", "y")];
        assert!(still_bound(&tops, &bound).is_ok());
        tops[0].title = "new title".into();
        assert!(still_bound(&tops, &bound).is_ok(), "a title change keeps the binding");
        tops[0].app_id = "org.example.Other".into();
        assert!(still_bound(&tops, &bound).unwrap_err().contains("app id changed"));
        tops[0].app_id = bound.app_id.clone();
        tops[0].closed = true;
        assert!(still_bound(&tops, &bound).unwrap_err().contains("closed"));
        tops.remove(0);
        assert!(still_bound(&tops, &bound).unwrap_err().contains("gone"));
    }

    #[test]
    fn the_capture_origin_in_atspi_coordinates() {
        // GTK 3 on COSMIC: a 20 px shadow on every side.
        assert_eq!(content_origin([851, 522], [811, 482]), [20.0, 20.0]);
        // Same size: no decoration either way.
        assert_eq!(content_origin([400, 300], [400, 300]), [0.0, 0.0]);
        // A server-side title bar of 30 and a border of 1.
        assert_eq!(content_origin([400, 300], [402, 331]), [-1.0, -30.0]);
        // A buffer at another scale: no guess.
        assert_eq!(content_origin([400, 300], [800, 600]), [0.0, 0.0]);
    }

    #[test]
    fn output_bounds_and_order() {
        let hidpi = Output {
            name: "eDP-1".into(),
            logical: Some([0, 0, 1440, 900]),
            mode: Some([2880, 1800]),
            scale: 2,
        };
        assert_eq!(hidpi.bounds(), Some([0.0, 0.0, 1440.0, 900.0]));
        let no_xdg = Output {
            name: "HDMI-A-1".into(),
            logical: None,
            mode: Some([3840, 2160]),
            scale: 2,
        };
        assert_eq!(no_xdg.bounds(), Some([0.0, 0.0, 1920.0, 1080.0]));
        assert_eq!(Output::default().bounds(), None);
        let right = Output {
            name: "DP-2".into(),
            logical: Some([1440, 0, 1920, 1080]),
            ..Default::default()
        };
        let mut outs = vec![right.clone(), hidpi.clone()];
        order_outputs(&mut outs);
        assert_eq!(outs, vec![hidpi, right]);
    }
}
