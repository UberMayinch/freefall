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
//! when several windows carry that title, its `app_id` must match the app's
//! name. Exactly one window must remain. From then on the binding is the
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

fn app_id_matches(app_id: &str, key: &str) -> bool {
    let key = key.trim();
    if key.is_empty() || app_id.is_empty() {
        return false;
    }
    // "org.gnome.TextEditor" matches "org.gnome.TextEditor" and "texteditor".
    app_id.eq_ignore_ascii_case(key)
        || app_id
            .rsplit('.')
            .next()
            .is_some_and(|last| last.eq_ignore_ascii_case(key))
}

/// The one open window of the target. `titles` are the target's own window
/// titles (`atspi::window_titles`); `names` are the app's names (what the
/// user typed, its process and AT-SPI names), used only to choose between
/// windows that carry the same title.
pub fn pick_toplevel<'a>(tops: &'a [Toplevel], titles: &[String], names: &[String]) -> Result<&'a Toplevel, String> {
    if titles.is_empty() {
        return Err("the app reports no window over AT-SPI, so its window can not be told apart".into());
    }
    let by_title: Vec<&Toplevel> = tops
        .iter()
        .filter(|t| !t.closed && !t.title.trim().is_empty() && titles.iter().any(|x| x == t.title.trim()))
        .collect();
    let hits: Vec<&Toplevel> = if by_title.len() > 1 {
        by_title
            .into_iter()
            .filter(|t| names.iter().any(|n| app_id_matches(&t.app_id, n)))
            .collect()
    } else {
        by_title
    };
    match hits.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "no open window shows one of the app's window titles ({}); open app ids: {}",
            quoted(titles.iter().map(String::as_str)),
            app_ids(tops)
        )),
        many => Err(format!(
            "{} open windows carry the app's window title ({}); Private mode needs exactly one",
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
    fn binds_the_window_that_carries_the_targets_own_title() {
        let tops = vec![
            top("a", "org.gnome.TextEditor", "notes.txt"),
            top("b", "Brave-browser", "Chat - Signal"),
            top("c", "org.wezfurlong.wezterm", "zsh"),
        ];
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // The app id and the process name need not agree (Brave: "Brave-browser" and "brave").
        let b = pick_toplevel(&tops, &t(&["Chat - Signal"]), &t(&["brave"])).unwrap();
        assert_eq!(b.identifier, "b");
        assert_eq!(pick_toplevel(&tops, &t(&["notes.txt"]), &[]).unwrap().identifier, "a");
        // No title of the target's own windows is open: refused, naming the open app ids.
        let err = pick_toplevel(&tops, &t(&["Signal"]), &t(&["signal"])).unwrap_err();
        assert!(err.contains("no open window") && err.contains("Brave-browser"), "{err}");
        // The name the user typed never matches a title, nor does part of a title.
        assert!(pick_toplevel(&tops, &t(&["Chat"]), &t(&["Chat - Signal"])).is_err());
        // An app that reports no window over AT-SPI is refused.
        assert!(pick_toplevel(&tops, &[], &t(&["zsh"])).unwrap_err().contains("AT-SPI"));
        // Blank titles never match.
        let blank = vec![top("x", "app", "")];
        assert!(pick_toplevel(&blank, &t(&[""]), &t(&["app"])).is_err());
    }

    #[test]
    fn the_app_id_chooses_between_windows_with_the_same_title() {
        let mut tops = vec![
            top("a", "org.wezfurlong.wezterm", "zsh"),
            top("b", "com.mitchellh.ghostty", "zsh"),
        ];
        let zsh = vec!["zsh".to_string()];
        let names = vec!["wezterm-gui".to_string(), "wezterm".to_string()];
        assert_eq!(pick_toplevel(&tops, &zsh, &names).unwrap().identifier, "a");
        // Neither app id matches: refused rather than guessed.
        assert!(pick_toplevel(&tops, &zsh, &["kitty".to_string()]).is_err());
        // A prefix or a middle segment of an app id is not a match.
        assert!(pick_toplevel(&tops, &zsh, &["org".to_string()]).is_err());
        assert!(pick_toplevel(&tops, &zsh, &["wezfurlong".to_string()]).is_err());
        // Two windows of the same app with the same title: refused.
        tops[1].app_id = "org.wezfurlong.wezterm".into();
        let err = pick_toplevel(&tops, &zsh, &names).unwrap_err();
        assert!(err.contains("2 open windows") && err.contains("exactly one"), "{err}");
        // A closed window no longer counts.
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
