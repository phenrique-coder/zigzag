//! Zoom that counts from the design's real size: 100% (View › Actual
//! Size) shows a millimetre of the design as a millimetre of the screen,
//! as Wilcom's and Hatch's Zoom 1:1 and Illustrator's (and VectorCraft's)
//! Actual Size with Display Print Size on do.
//!
//! The screen's size is what the system says of the display the window
//! is on (VectorCraft's `screen_density.rs` does the same):
//!
//! - macOS: `CGDisplayScreenSize` against the display's size in points.
//! - Windows: the monitor's raw density (`GetDpiForMonitor`).
//! - Linux: the window's Wayland `wl_output` or X11 `xrandr` output,
//!   refined with the monitor's 1-mm EDID dimensions.
//! - Elsewhere, or a display that says nothing believable: 96 of the
//!   system's points to an inch, as Windows counts at 100%.
//!
//! The keys 1, 2 and 3 are zooms to come back to while digitizing: 1 is
//! the real size, 2 and 3 the two zooms set in Settings › General (300%
//! and 600% to start with). A key takes the view there, about the
//! pointer; the same key again goes back to where the view was.

use crate::app::Studio;
use crate::canvas::View;
use eframe::egui::{self, Pos2};
use zigzag::i18n::tr;

/// An inch, in millimetres.
const MM_PER_INCH: f32 = 25.4;

/// What's assumed of a display that doesn't say how large it is: the
/// system's points to a millimetre (96 an inch).
const FALLBACK_POINTS_PER_MM: f32 = 96.0 / MM_PER_INCH;

/// How often the display is looked at again, in seconds (the window may
/// have moved to another one).
const LOOK_EVERY: f64 = 1.0;

/// The zooms the status bar offers, in percent.
pub const STOPS: [f32; 9] = [25.0, 50.0, 100.0, 150.0, 200.0, 300.0, 400.0, 600.0, 800.0];

/// The zooms the keys 2 and 3 start with, in percent.
pub const FIRST_KEYS: [u32; 2] = [300, 600];

/// The zooms a key may be set to, in percent.
pub const KEY_RANGE: std::ops::RangeInclusive<u32> = 25..=2000;

/// Sensible bounds for a multiplicative correction to a display's reported size.
pub const SCALE_RANGE: std::ops::RangeInclusive<f32> = 0.25..=4.0;

/// Sensible bounds for manual monitor calibration when a display reports no size, in PPI.
pub const PPI_RANGE: std::ops::RangeInclusive<f32> = 30.0..=1000.0;

/// Manual screen calibration saved for a physical monitor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScreenCalibration {
    /// Multiplicative correction to the display's reported automatic density
    /// (`device_per_mm * factor`), so changing OS display scaling or backing
    /// resolution keeps 100% accurate.
    Scale(f32),
    /// Device-pixel PPI for displays that don't report their physical size.
    Ppi(f32),
}

impl ScreenCalibration {
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        if let Some(s) = v
            .get("scale")
            .and_then(|x| x.as_f64())
            .map(|n| n as f32)
            .filter(|s| s.is_finite() && SCALE_RANGE.contains(s))
        {
            return Some(Self::Scale(s));
        }
        let ppi = v
            .get("ppi")
            .and_then(|x| x.as_f64())
            .or_else(|| v.as_f64())
            .map(|n| n as f32)
            .filter(|p| p.is_finite() && PPI_RANGE.contains(p))?;
        Some(Self::Ppi(ppi))
    }

    pub fn to_json(self) -> serde_json::Value {
        match self {
            Self::Scale(s) => serde_json::json!({ "scale": s }),
            Self::Ppi(p) => serde_json::json!({ "ppi": p }),
        }
    }
}

#[derive(Default)]
pub struct Zoom {
    /// The display's device pixels to a millimetre, as last measured:
    /// `None` when it doesn't say (the fallback is used).
    device_per_mm: Option<f32>,
    /// Manual calibration for the current monitor.
    calibration: Option<ScreenCalibration>,
    /// Stable hardware identifier of the monitor the window is currently on.
    monitor_id: String,
    /// Human-readable name of the monitor the window is currently on.
    monitor_name: Option<String>,
    /// The system's device pixels to a point there.
    native: f32,
    /// The window's pixels to a point (with the interface size).
    ppp: f32,
    /// When the display was last looked at.
    looked: Option<f64>,
    /// True when running on a native Wayland surface (monitor tracking comes
    /// from `wl_surface` enter/leave rather than global window coordinates).
    wayland_session: bool,
    /// When the Wayland surface's `wl_output` was last sampled.
    wayland_looked: Option<f64>,
    /// Where the pointer is, as of this frame: what a zoom key zooms
    /// about.
    pointer: Option<Pos2>,
    /// Where the view was before a zoom key took it elsewhere, and the
    /// zoom that key went to: the same key again goes back.
    back: Option<(View, f32)>,
    /// The zoom being typed in the status bar, while it's being typed.
    pub(crate) typed: Option<String>,
}

impl Zoom {
    /// The automatic (uncalibrated) device pixels to a millimetre.
    fn automatic_device_per_mm(&self) -> f32 {
        let native = if self.native > 0.0 { self.native } else { 1.0 };
        self.device_per_mm.unwrap_or(FALLBACK_POINTS_PER_MM * native)
    }

    /// Device pixels to a millimetre under `cal`.
    fn device_per_mm_with(&self, cal: Option<ScreenCalibration>) -> f32 {
        let auto = self.automatic_device_per_mm();
        match cal {
            Some(ScreenCalibration::Scale(k)) if k.is_finite() && k > 0.0 => auto * k,
            Some(ScreenCalibration::Ppi(ppi)) if ppi.is_finite() && ppi > 0.0 => ppi / MM_PER_INCH,
            _ => auto,
        }
    }

    /// The effective device pixels to a millimetre on the current monitor,
    /// preferring manual calibration when set.
    fn effective_device_per_mm(&self) -> f32 {
        self.device_per_mm_with(self.calibration)
    }

    /// The window's points to a millimetre of the screen.
    fn points_per_mm(&self) -> f32 {
        let ppp = if self.ppp > 0.0 { self.ppp } else { 1.0 };
        self.effective_device_per_mm() / ppp
    }
}

impl Studio {
    /// Sample the native window handle when running under eframe. On Wayland,
    /// global window coordinates do not exist (`outer_rect` is `None`), so we
    /// read the `wl_output` currently entered by the window's `wl_surface`
    /// directly from winit's Wayland state.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    pub(crate) fn note_window_frame(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        #[cfg(target_os = "linux")]
        {
            if cfg!(test) {
                return;
            }
            use raw_window_handle::{
                HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
            };
            let (Ok(dh), Ok(wh)) = (frame.display_handle(), frame.window_handle()) else {
                return;
            };
            let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) =
                (dh.as_raw(), wh.as_raw())
            else {
                return;
            };
            self.zoom.wayland_session = true;
            let now = ctx.input(|i| i.time);
            // Poll quickly (every 0.25s, or every frame until the compositor
            // sends the initial `wl_surface.enter`) — purely in-memory.
            if self.zoom.wayland_looked.is_some_and(|t| now - t < 0.25) {
                return;
            }
            let native = ctx
                .input(|i| i.viewport().native_pixels_per_point)
                .unwrap_or(1.0);
            self.zoom.native = native;
            if let Some(probe) =
                linux::query_wayland(ctx, d.display.as_ptr(), w.surface.as_ptr(), native)
            {
                self.zoom.wayland_looked = Some(now);
                let changed = self.zoom.monitor_id != probe.id
                    || self.zoom.monitor_name != probe.name
                    || self.zoom.device_per_mm != probe.px_per_mm;
                self.zoom.monitor_id = probe.id;
                self.zoom.monitor_name = probe.name;
                self.zoom.device_per_mm = probe.px_per_mm;
                self.sync_display_calibration();
                if changed {
                    ctx.request_repaint();
                }
            }
        }
    }

    /// Look at the display the window is on (once a second): how large
    /// it is, so 100% can be the design's real size.
    pub(crate) fn measure_screen(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        self.zoom.ppp = ctx.pixels_per_point();
        self.zoom.pointer = ctx.pointer_hover_pos();
        // (A test is on no display: the one the tests run beside isn't
        // theirs to measure.)
        if cfg!(test) {
            self.sync_display_calibration();
            return;
        }
        if !self.zoom.wayland_session && self.zoom.looked.is_none_or(|t| now - t >= LOOK_EVERY) {
            self.zoom.looked = Some(now);
            let (native, outer, mon_size) = ctx.input(|i| {
                (
                    i.viewport().native_pixels_per_point,
                    i.viewport().outer_rect,
                    i.viewport().monitor_size,
                )
            });
            let native = native.unwrap_or(1.0);
            self.zoom.native = native;
            // (The window's middle in the system's points: egui's are scaled
            // by the interface size.)
            let at = outer.map(|r| r.center().to_vec2() * ctx.zoom_factor());
            let at_pt = at.map(|v| (v.x as f64, v.y as f64));
            let mon_pt = mon_size.map(|s| (s.x, s.y));
            let probe = query_display(ctx, at_pt, native, mon_pt);
            self.zoom.monitor_id = probe.id;
            self.zoom.monitor_name = probe.name;
            self.zoom.device_per_mm = probe.px_per_mm;
        }
        self.sync_display_calibration();
    }

    /// Stable hardware identifier of the monitor the window is currently on.
    pub(crate) fn monitor_key(&self) -> &str {
        if self.zoom.monitor_id.is_empty() {
            "default"
        } else {
            &self.zoom.monitor_id
        }
    }

    /// Human-readable monitor name (e.g. `"Built-in Retina Display"`,
    /// `"DELL U2723QE"`, `"HDMI-1"`), when known.
    pub(crate) fn monitor_display_name(&self) -> Option<&str> {
        self.zoom.monitor_name.as_deref()
    }

    /// Whether the display said how large it is or was calibrated manually
    /// (100% is a guess when neither holds).
    pub(crate) fn screen_measured(&self) -> bool {
        self.zoom.calibration.is_some() || self.zoom.device_per_mm.is_some()
    }

    /// Whether the current monitor has a manual calibration.
    pub(crate) fn screen_calibrated(&self) -> bool {
        self.zoom.calibration.is_some()
    }

    /// Refresh cached calibration after `prefs.display_calibration` changes.
    pub(crate) fn sync_display_calibration(&mut self) {
        self.zoom.calibration = self
            .prefs
            .display_calibration
            .get(self.monitor_key())
            .copied();
    }

    /// Window points per millimetre for `prefs` at `ppp` pixels-per-point.
    pub(crate) fn screen_points_per_mm_for(
        &self,
        prefs: &crate::settings::Prefs,
        ppp: f32,
    ) -> f32 {
        let cal = prefs.display_calibration.get(self.monitor_key()).copied();
        let ppp = if ppp > 0.0 { ppp } else { 1.0 };
        self.zoom.device_per_mm_with(cal) / ppp
    }

    /// Save a ruler measurement (`measured_mm` measured against a `ruler_mm`
    /// on-screen ruler) into `prefs` for the current monitor. When the display
    /// reports its size, saves a multiplicative correction to the automatic
    /// value so changing display scaling keeps the calibration accurate;
    /// otherwise saves a device-pixel PPI fallback.
    pub(crate) fn calibrate_screen_in_prefs(
        &self,
        prefs: &mut crate::settings::Prefs,
        ruler_mm: f64,
        measured_mm: f64,
    ) {
        if !ruler_mm.is_finite() || !measured_mm.is_finite() || ruler_mm <= 0.0 || measured_mm <= 0.0
        {
            return;
        }
        let ratio = (ruler_mm / measured_mm) as f32;
        let key = self.monitor_key().to_string();
        let existing = prefs.display_calibration.get(&key).copied();
        let auto_dpmm = self.zoom.automatic_device_per_mm();
        let next = if self.zoom.device_per_mm.is_some() {
            let cur_scale = match existing {
                Some(ScreenCalibration::Scale(k)) if k.is_finite() && k > 0.0 => k,
                Some(ScreenCalibration::Ppi(p)) if p.is_finite() && p > 0.0 && auto_dpmm > 0.0 => {
                    (p / MM_PER_INCH) / auto_dpmm
                }
                _ => 1.0,
            };
            ScreenCalibration::Scale(
                (cur_scale * ratio).clamp(*SCALE_RANGE.start(), *SCALE_RANGE.end()),
            )
        } else {
            let auto_ppi = auto_dpmm * MM_PER_INCH;
            let cur_ppi = match existing {
                Some(ScreenCalibration::Ppi(p)) if p.is_finite() && p > 0.0 => p,
                Some(ScreenCalibration::Scale(k)) if k.is_finite() && k > 0.0 => auto_ppi * k,
                _ => auto_ppi,
            };
            ScreenCalibration::Ppi((cur_ppi * ratio).clamp(*PPI_RANGE.start(), *PPI_RANGE.end()))
        };
        prefs.display_calibration.insert(key, next);
    }

    /// The view's zoom in percent: 100 is the design's real size.
    pub(crate) fn zoom_percent(&self) -> f32 {
        self.ws.view.scale / self.zoom.points_per_mm() * 100.0
    }

    /// Zoom to `percent` of the real size, keeping the design point under
    /// `anchor` (the canvas's middle when it's `None`) where it is.
    pub(crate) fn zoom_to_percent(&mut self, percent: f32, anchor: Option<Pos2>) {
        let rect = self.ws.canvas_rect;
        if rect.width() <= 0.0 || !percent.is_finite() || percent <= 0.0 {
            return;
        }
        let want = self.zoom.points_per_mm() * percent / 100.0;
        let at = anchor.filter(|p| rect.contains(*p)).unwrap_or(rect.center());
        self.ws.view.zoom_at(rect, at, want / self.ws.view.scale);
    }

    /// A zoom key (1, 2, 3, or View › Actual Size): to `percent`, about
    /// the pointer; pressed at that zoom, back to where the view was.
    pub(crate) fn zoom_key(&mut self, percent: f32) {
        if let Some((view, went)) = self.zoom.back
            && (went - percent).abs() < 0.01
            && (self.zoom_percent() - percent).abs() < 0.5
        {
            self.ws.view = view;
            self.zoom.back = None;
            return;
        }
        // (Coming back from another key's zoom goes back to the view
        // before either.)
        let from = match self.zoom.back {
            Some((view, went)) if (self.zoom_percent() - went).abs() < 0.5 => view,
            _ => self.ws.view,
        };
        self.zoom_to_percent(percent, self.zoom.pointer);
        self.zoom.back = Some((from, percent));
    }

    /// The zoom of key `n` (1, 2 or 3), in percent.
    pub(crate) fn zoom_key_percent(&self, n: usize) -> f32 {
        match n {
            2 | 3 => self.prefs.zoom_keys[n - 2] as f32,
            _ => 100.0,
        }
    }

    /// A view another tab had: no zoom key's way back applies to it.
    pub(crate) fn forget_zoom_back(&mut self) {
        self.zoom.back = None;
    }

    /// The status bar's zoom: what it is, typed over to set it, and a
    /// menu of the usual ones.
    pub(crate) fn zoom_control(&mut self, ui: &mut egui::Ui) {
        let now = self.zoom_percent();
        let mut open = false;
        let mut chosen: Option<f32> = None;
        let mut fit = false;
        let mut calibrate = false;
        let shown = fmt_percent(now);
        let about = if self.screen_calibrated() {
            tr("Zoom: 100% is your design's real size on this screen (calibrated)")
        } else if self.screen_measured() {
            tr("Zoom: 100% is your design's real size on this screen")
        } else {
            tr("Zoom: this display doesn't say how large it is, so 100% is about the real size")
        };
        let r = egui::ComboBox::from_id_salt("zoom")
            .selected_text(egui::RichText::new(&shown).size(11.0))
            .width(48.0)
            .height(420.0)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show_ui(ui, |ui| {
                use crate::flyout::{RowIcon, menu_row, menu_separator};
                open = true;
                ui.set_min_width(200.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                // Typed: a number, with or without its %.
                let text = self.zoom.typed.get_or_insert_with(|| format!("{:.0}", now.round()));
                let r = ui.add(
                    egui::TextEdit::singleline(text)
                        .desired_width(184.0)
                        .hint_text(tr("Zoom %")),
                );
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    if let Some(v) = parse_percent(text) {
                        chosen = Some(v);
                    }
                    ui.close();
                }
                menu_separator(ui);
                for stop in STOPS.iter().rev() {
                    let key = (1..=3)
                        .find(|&n| (self.zoom_key_percent(n) - stop).abs() < 0.01)
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    let at = (now - stop).abs() < 0.5;
                    if menu_row(ui, RowIcon::None, &fmt_percent(*stop), &key, at, true).clicked() {
                        chosen = Some(*stop);
                        ui.close();
                    }
                }
                // A key's zoom that isn't one of the stops.
                for n in 2..=3 {
                    let k = self.zoom_key_percent(n);
                    if !STOPS.iter().any(|s| (s - k).abs() < 0.01)
                        && menu_row(
                            ui,
                            RowIcon::None,
                            &fmt_percent(k),
                            &n.to_string(),
                            (now - k).abs() < 0.5,
                            true,
                        )
                        .clicked()
                    {
                        chosen = Some(k);
                        ui.close();
                    }
                }
                menu_separator(ui);
                let fit_key = self
                    .shortcut_for_action(
                        crate::commands::Action::ZoomFit,
                        Some(crate::commands::Sc {
                            key: egui::Key::Num0,
                            cmd: true,
                            shift: false,
                            alt: false,
                        }),
                    )
                    .map(|sc| ui.ctx().format_shortcut(&sc.egui()))
                    .unwrap_or_default();
                if menu_row(ui, RowIcon::None, tr("Zoom to Fit"), &fit_key, false, true).clicked() {
                    fit = true;
                    ui.close();
                }
                menu_separator(ui);
                if menu_row(ui, RowIcon::None, tr("Calibrate Screen…"), "", false, true).clicked()
                {
                    calibrate = true;
                    ui.close();
                }
            })
            .response
            .on_hover_text(about);
        // (Named for what it is, not for the zoom it shows.)
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, tr("Zoom level")));
        // (Closed: what's typed starts from the zoom next time.)
        if !open || chosen.is_some() || fit || calibrate {
            self.zoom.typed = None;
        }
        if let Some(v) = chosen {
            self.zoom_to_percent(v, None);
        } else if fit {
            self.request_fit();
        } else if calibrate {
            self.open_settings(crate::settings::Section::General);
            self.settings_ui.to_screen_size = true;
        }
    }
}

/// A zoom as the status bar shows it: whole percent, or one decimal
/// under 10%.
pub fn fmt_percent(v: f32) -> String {
    if v < 9.95 {
        format!("{v:.1}%")
    } else {
        format!("{:.0}%", v.round())
    }
}

/// A typed zoom: "300", "300%", " 2.5 % " (commas as decimal points too).
pub fn parse_percent(s: &str) -> Option<f32> {
    let t = s.trim().trim_end_matches('%').trim().replace(',', ".");
    t.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

struct DisplayProbe {
    id: String,
    name: Option<String>,
    px_per_mm: Option<f32>,
}

/// Query a stable hardware monitor identifier, a human-readable display name,
/// and the automatic physical density (device pixels per millimetre) for the
/// monitor containing `at` (in system points).
#[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(unused_variables))]
fn query_display(
    ctx: &egui::Context,
    at: Option<(f64, f64)>,
    native: f32,
    mon_size: Option<(f32, f32)>,
) -> DisplayProbe {
    #[cfg(target_os = "macos")]
    {
        mac::query(at, native)
    }
    #[cfg(target_os = "windows")]
    {
        let at_px = at.map(|(x, y)| (x * native as f64, y * native as f64));
        win::query(at_px).unwrap_or_else(|| DisplayProbe {
            id: fallback_display_id(native, mon_size),
            name: None,
            px_per_mm: None,
        })
    }
    #[cfg(target_os = "linux")]
    {
        linux::query(ctx, at, native, mon_size).unwrap_or_else(|| DisplayProbe {
            id: fallback_display_id(native, mon_size),
            name: None,
            px_per_mm: None,
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = (ctx, at);
        DisplayProbe {
            id: fallback_display_id(native, mon_size),
            name: None,
            px_per_mm: None,
        }
    }
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn fallback_display_id(native: f32, mon_size: Option<(f32, f32)>) -> String {
    match mon_size {
        Some((w, h)) if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 => {
            let scale = if native.is_finite() && native > 0.0 {
                (native * 100.0).round() as u32
            } else {
                100
            };
            format!(
                "{}x{}@{}x",
                (w * native).round() as u32,
                (h * native).round() as u32,
                scale
            )
        }
        _ => "default".to_string(),
    }
}

/// Whether a display's two densities (to a millimetre) are believable:
/// square pixels, and within what screens are made at.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux")),
    allow(dead_code)
)]
fn believable(x: f64, y: f64, low: f64, high: f64) -> Option<f64> {
    let (a, b) = (x.max(y), x.min(y));
    (x.is_finite() && y.is_finite() && b > low && a < high && (a - b) / a < 0.1)
        .then_some((x + y) / 2.0)
}

/// Parsed hardware identity and physical dimensions from a 128-byte VESA EDID block.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", test)),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq)]
struct EdidInfo {
    hardware_id: String,
    model_name: Option<String>,
    cm_w_mm: f64,
    cm_h_mm: f64,
    exact_w_mm: Option<f64>,
    exact_h_mm: Option<f64>,
}

#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", test)),
    allow(dead_code)
)]
fn parse_edid(edid: &[u8]) -> Option<EdidInfo> {
    if edid.len() < 128 || edid[0..8] != [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00] {
        return None;
    }
    let mfg_raw = ((edid[8] as u16) << 8) | (edid[9] as u16);
    let mut mfg = String::with_capacity(3);
    for shift in [10, 5, 0] {
        let code = ((mfg_raw >> shift) & 0x1f) as u8;
        if (1..=26).contains(&code) {
            mfg.push((b'A' + code - 1) as char);
        }
    }
    if mfg.len() != 3 {
        mfg = format!("{mfg_raw:04X}");
    }
    let product = u16::from_le_bytes([edid[10], edid[11]]);
    let serial_num = u32::from_le_bytes([edid[12], edid[13], edid[14], edid[15]]);

    let mut model_name = None;
    let mut serial_str = None;
    for offset in [54_usize, 72, 90, 108] {
        let blk = &edid[offset..offset + 18];
        if blk[0..3] == [0, 0, 0] && blk[4] == 0 {
            let text = parse_edid_text(&blk[5..18]);
            match blk[3] {
                0xfc if !text.is_empty() => model_name = Some(text),
                0xff if !text.is_empty() => serial_str = Some(text),
                _ => {}
            }
        }
    }

    let hardware_id = if let Some(s) = serial_str {
        format!("edid:{mfg}-{product:04x}-{s}")
    } else if serial_num != 0 && serial_num != 0x0101_0101 {
        format!("edid:{mfg}-{product:04x}-{serial_num:08x}")
    } else {
        format!("edid:{mfg}-{product:04x}")
    };

    let cm_w_mm = edid[21] as f64 * 10.0;
    let cm_h_mm = edid[22] as f64 * 10.0;

    // First Detailed Timing Descriptor (bytes 54..72) carries 1-mm dimensions
    // whereas Wayland compositors often expose bytes 21..22 rounded to whole cm.
    let dtd = &edid[54..72];
    let (exact_w_mm, exact_h_mm) = if dtd[0] != 0 || dtd[1] != 0 {
        let w = (dtd[12] as u16 | (((dtd[14] as u16) & 0xF0) << 4)) as f64;
        let h = (dtd[13] as u16 | (((dtd[14] as u16) & 0x0F) << 8)) as f64;
        let valid = w > 0.0
            && h > 0.0
            && (cm_w_mm == 0.0 || (w - cm_w_mm).abs() <= 15.0)
            && (cm_h_mm == 0.0 || (h - cm_h_mm).abs() <= 15.0);
        if valid {
            (Some(w), Some(h))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    Some(EdidInfo {
        hardware_id,
        model_name,
        cm_w_mm,
        cm_h_mm,
        exact_w_mm,
        exact_h_mm,
    })
}

#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", test)),
    allow(dead_code)
)]
fn parse_edid_text(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|&b| b == b'\n' || b == b'\r' || b == 0)
        .unwrap_or(bytes.len());
    bytes[..end]
        .iter()
        .copied()
        .filter(|b| b.is_ascii_graphic() || *b == b' ')
        .map(char::from)
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{DisplayProbe, EdidInfo, parse_edid};
    use eframe::egui;
    use std::ffi::c_void;
    use std::process::{Command, Stdio};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    #[derive(Clone, Debug, PartialEq)]
    pub(super) struct DrmEdid {
        pub connector: String,
        pub info: EdidInfo,
    }

    #[derive(Clone, Debug, PartialEq)]
    pub(super) struct Output {
        pub name: String,
        pub hardware_id: String,
        pub display_name: String,
        pub primary: bool,
        pub x: i32,
        pub y: i32,
        pub w_px: u32,
        pub h_px: u32,
        pub px_per_mm: Option<f32>,
    }

    fn norm_connector(s: &str) -> String {
        s.to_ascii_lowercase()
            .replace("-a-", "-")
            .replace("-b-", "-")
    }

    fn connector_family(s: &str) -> &str {
        s.split('-').next().unwrap_or(s)
    }

    /// Match a connector (`"HDMI-1"`, `"HDMI-A-0"`, `"eDP-1"`) to its DRM EDID
    /// record, returning `(hardware_id, model_name, refined_w_mm, refined_h_mm)`.
    /// If two simultaneously connected monitors share the exact same unserialized
    /// EDID hardware ID, disambiguates them by normalized connector so each keeps
    /// its own calibration while single/serialized monitors stay port-independent.
    pub(super) fn match_edid(
        edids: &[DrmEdid],
        connector_name: &str,
        w_mm: f64,
        h_mm: f64,
    ) -> (Option<String>, Option<String>, f64, f64) {
        if edids.is_empty() {
            return (None, None, w_mm, h_mm);
        }
        let wanted = norm_connector(connector_name);
        let found = edids
            .iter()
            .find(|e| norm_connector(&e.connector) == wanted)
            .or_else(|| {
                let fam = connector_family(&wanted);
                edids.iter().find(|e| {
                    connector_family(&norm_connector(&e.connector)) == fam
                        && w_mm > 0.0
                        && h_mm > 0.0
                        && (e.info.cm_w_mm - w_mm).abs() <= 12.0
                        && (e.info.cm_h_mm - h_mm).abs() <= 12.0
                })
            });
        let Some(e) = found else {
            return (None, None, w_mm, h_mm);
        };
        let duplicates = edids
            .iter()
            .filter(|other| other.info.hardware_id == e.info.hardware_id)
            .count();
        let hw_id = if duplicates > 1 {
            format!("{}@{}", e.info.hardware_id, norm_connector(&e.connector))
        } else {
            e.info.hardware_id.clone()
        };
        let (rw, rh) = match (e.info.exact_w_mm, e.info.exact_h_mm) {
            (Some(ew), Some(eh))
                if w_mm <= 0.0
                    || ((e.info.cm_w_mm - w_mm).abs() <= 15.0
                        && (e.info.cm_h_mm - h_mm).abs() <= 15.0) =>
            {
                (ew, eh)
            }
            _ => (w_mm, h_mm),
        };
        (Some(hw_id), e.info.model_name.clone(), rw, rh)
    }

    fn read_drm_edids_blocking() -> Vec<DrmEdid> {
        let mut list = Vec::new();
        let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
            return list;
        };
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(fname) = fname.to_str() else {
                continue;
            };
            let Some((_, connector)) = fname.split_once('-') else {
                continue;
            };
            let dir = entry.path();
            let Ok(status) = std::fs::read_to_string(dir.join("status")) else {
                continue;
            };
            if status.trim() != "connected" {
                continue;
            }
            if let Ok(bytes) = std::fs::read(dir.join("edid"))
                && let Some(info) = parse_edid(&bytes)
            {
                list.push(DrmEdid {
                    connector: connector.to_string(),
                    info,
                });
            }
        }
        list.sort_by(|a, b| a.connector.cmp(&b.connector));
        list
    }

    /// Background cache so neither `xrandr` nor `/sys/class/drm` reads ever run
    /// on the UI thread.
    #[derive(Default)]
    struct ProbeCache {
        edids: Vec<DrmEdid>,
        outputs: Vec<Output>,
        edids_at: Option<Instant>,
        outputs_at: Option<Instant>,
        in_flight: bool,
    }

    fn probe_snapshot(ctx: &egui::Context, need_xrandr: bool) -> (Vec<DrmEdid>, Vec<Output>) {
        static CACHE: OnceLock<Mutex<ProbeCache>> = OnceLock::new();
        let lock = CACHE.get_or_init(|| Mutex::new(ProbeCache::default()));
        let mut spawn_xrandr = false;
        let mut spawn_edids = false;
        let snap = if let Ok(mut g) = lock.lock() {
            let stale_edids = g
                .edids_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
            let stale_outputs = need_xrandr
                && g.outputs_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
            if !g.in_flight && (stale_edids || stale_outputs) {
                g.in_flight = true;
                spawn_edids = stale_edids;
                spawn_xrandr = stale_outputs;
            }
            (g.edids.clone(), g.outputs.clone())
        } else {
            return (Vec::new(), Vec::new());
        };

        if spawn_edids || spawn_xrandr {
            let ctx = ctx.clone();
            let _ = std::thread::Builder::new()
                .name("zigzag-display-probe".into())
                .spawn(move || {
                    let new_edids = if spawn_edids {
                        Some(read_drm_edids_blocking())
                    } else {
                        None
                    };
                    let edids_for_xrandr = match &new_edids {
                        Some(e) => e.clone(),
                        None => lock
                            .lock()
                            .map(|g| g.edids.clone())
                            .unwrap_or_default(),
                    };
                    let new_outputs = if spawn_xrandr {
                        Some(
                            Command::new("xrandr")
                                .arg("--current")
                                .stdin(Stdio::null())
                                .stderr(Stdio::null())
                                .output()
                                .ok()
                                .filter(|o| o.status.success())
                                .map(|o| {
                                    parse_xrandr_with_edids(
                                        &String::from_utf8_lossy(&o.stdout),
                                        &edids_for_xrandr,
                                    )
                                })
                                .unwrap_or_default(),
                        )
                    } else {
                        None
                    };
                    let mut changed = false;
                    if let Ok(mut g) = lock.lock() {
                        let now = Instant::now();
                        if let Some(e) = new_edids {
                            if g.edids != e {
                                g.edids = e;
                                changed = true;
                            }
                            g.edids_at = Some(now);
                        }
                        if let Some(o) = new_outputs {
                            if g.outputs != o {
                                g.outputs = o;
                                changed = true;
                            }
                            g.outputs_at = Some(now);
                        }
                        g.in_flight = false;
                    }
                    if changed {
                        ctx.request_repaint();
                    }
                });
        }
        snap
    }

    /// Native Wayland query: reads the `WlOutput` currently entered by `surface_ptr`
    /// from winit's `SurfaceData` / `OutputData` without blocking the UI thread.
    pub(super) fn query_wayland(
        ctx: &egui::Context,
        display_ptr: *mut c_void,
        surface_ptr: *mut c_void,
        native: f32,
    ) -> Option<DisplayProbe> {
        use sctk::compositor::SurfaceData;
        use sctk::output::OutputData;
        use wayland_backend::client::{Backend, ObjectId};
        use wayland_client::protocol::wl_output::Transform;
        use wayland_client::protocol::wl_surface::WlSurface;
        use wayland_client::{Connection, Proxy};

        if display_ptr.is_null() || surface_ptr.is_null() {
            return None;
        }
        // SAFETY: `display_ptr` and `surface_ptr` come from `eframe::Frame`'s live
        // Wayland handles during `App::logic`; `Connection` is dropped before returning.
        let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
        let conn = Connection::from_backend(backend);
        let surface_id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), surface_ptr.cast()) }.ok()?;
        let surface = WlSurface::from_id(&conn, surface_id).ok()?;
        let surface_data = surface.data::<SurfaceData>()?;
        let output = surface_data.outputs().last()?;
        let output_data = output.data::<OutputData>()?;
        let (edids, _) = probe_snapshot(ctx, false);

        Some(output_data.with_output_info(|info| {
            let connector = info
                .name
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("wl-{}", info.id));
            let rotated = matches!(
                info.transform,
                Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270
            );
            let (raw_w, raw_h) = (info.physical_size.0 as f64, info.physical_size.1 as f64);
            let (edid_id, edid_model, edid_w, edid_h) =
                match_edid(&edids, &connector, raw_w, raw_h);
            let id = edid_id.unwrap_or_else(|| {
                if !info.make.is_empty() || !info.model.is_empty() {
                    format!(
                        "wl:{}:{}:{}",
                        info.make.trim(),
                        info.model.trim(),
                        connector
                    )
                } else {
                    format!("linux:{connector}")
                }
            });
            let wl_model = (!info.model.trim().is_empty()).then(|| info.model.trim().to_string());
            let name = edid_model.or(wl_model).or_else(|| Some(connector));
            let (mw, mh) = if rotated {
                (edid_h, edid_w)
            } else {
                (edid_w, edid_h)
            };
            let px_per_mm = if mw > 0.0 && mh > 0.0 {
                if let Some((lw, lh)) = info.logical_size.filter(|&(w, h)| w > 0 && h > 0) {
                    let scale = if native.is_finite() && native > 0.0 {
                        native as f64
                    } else {
                        1.0
                    };
                    super::believable(
                        (lw as f64 * scale) / mw,
                        (lh as f64 * scale) / mh,
                        40.0 / 25.4,
                        1000.0 / 25.4,
                    )
                    .map(|v| v as f32)
                } else if let Some(mode) = info
                    .modes
                    .iter()
                    .find(|m| m.current)
                    .or_else(|| info.modes.iter().find(|m| m.preferred))
                {
                    let (pw, ph) = if rotated {
                        (mode.dimensions.1, mode.dimensions.0)
                    } else {
                        (mode.dimensions.0, mode.dimensions.1)
                    };
                    super::believable(
                        pw as f64 / mw,
                        ph as f64 / mh,
                        40.0 / 25.4,
                        1000.0 / 25.4,
                    )
                    .map(|v| v as f32)
                } else {
                    None
                }
            } else {
                None
            };
            DisplayProbe {
                id,
                name,
                px_per_mm,
            }
        }))
    }

    #[cfg(test)]
    pub(super) fn parse_xrandr(text: &str) -> Vec<Output> {
        parse_xrandr_with_edids(text, &[])
    }

    pub(super) fn parse_xrandr_with_edids(text: &str, edids: &[DrmEdid]) -> Vec<Output> {
        let mut out = Vec::new();
        for line in text.lines() {
            let Some((before_paren, after_paren)) = line.split_once('(') else {
                continue;
            };
            let tokens: Vec<&str> = before_paren.split_whitespace().collect();
            if tokens.len() < 3 || tokens[1] != "connected" {
                continue;
            }
            let name = tokens[0].to_string();
            let primary = tokens.get(2) == Some(&"primary");
            let geom_idx = if primary { 3 } else { 2 };
            let Some(&geom) = tokens.get(geom_idx) else {
                continue;
            };
            let Some((wh, xy)) = geom.split_once('+') else {
                continue;
            };
            let Some((w_str, h_str)) = wh.split_once('x') else {
                continue;
            };
            let Some((x_str, y_str)) = xy.split_once('+') else {
                continue;
            };
            let (Ok(w_px), Ok(h_px), Ok(x), Ok(y)) = (
                w_str.parse::<u32>(),
                h_str.parse::<u32>(),
                x_str.parse::<i32>(),
                y_str.parse::<i32>(),
            ) else {
                continue;
            };
            if w_px == 0 || h_px == 0 {
                continue;
            }
            let rotated = tokens[geom_idx + 1..]
                .iter()
                .any(|&t| t == "left" || t == "right");
            let raw_mm = after_paren
                .split_once(')')
                .and_then(|(_, tail)| parse_mm_pair(tail))
                .unwrap_or((0.0, 0.0));
            let (edid_id, edid_model, edid_w, edid_h) =
                match_edid(edids, &name, raw_mm.0, raw_mm.1);
            let hardware_id = edid_id.unwrap_or_else(|| format!("linux:{name}"));
            let display_name = edid_model.unwrap_or_else(|| name.clone());
            let (mw, mh) = if rotated {
                (edid_h, edid_w)
            } else {
                (edid_w, edid_h)
            };
            let px_per_mm = if mw > 0.0 && mh > 0.0 {
                super::believable(
                    w_px as f64 / mw,
                    h_px as f64 / mh,
                    40.0 / 25.4,
                    1000.0 / 25.4,
                )
                .map(|v| v as f32)
            } else {
                None
            };
            out.push(Output {
                name,
                hardware_id,
                display_name,
                primary,
                x,
                y,
                w_px,
                h_px,
                px_per_mm,
            });
        }
        out
    }

    fn parse_mm_pair(tail: &str) -> Option<(f64, f64)> {
        let parts: Vec<&str> = tail.split_whitespace().collect();
        for win in parts.windows(3) {
            if win[1] == "x"
                && let (Some(w), Some(h)) = (win[0].strip_suffix("mm"), win[2].strip_suffix("mm"))
                && let (Ok(w), Ok(h)) = (w.parse::<f64>(), h.parse::<f64>())
            {
                return Some((w, h));
            }
        }
        None
    }

    pub(super) fn pick<'a>(
        outputs: &'a [Output],
        at: Option<(f64, f64)>,
        native: f32,
        mon_size: Option<(f32, f32)>,
    ) -> Option<(&'a Output, Option<f32>)> {
        if outputs.is_empty() {
            return None;
        }
        let chosen = if let Some((ax, ay)) = at {
            let px = ax * native as f64;
            let py = ay * native as f64;
            outputs
                .iter()
                .find(|o| {
                    px >= o.x as f64
                        && px < (o.x + o.w_px as i32) as f64
                        && py >= o.y as f64
                        && py < (o.y + o.h_px as i32) as f64
                })
                .or_else(|| {
                    outputs.iter().min_by(|a, b| {
                        let dist = |o: &Output| {
                            let cx = px.clamp(o.x as f64, (o.x + o.w_px as i32) as f64);
                            let cy = py.clamp(o.y as f64, (o.y + o.h_px as i32) as f64);
                            (px - cx).powi(2) + (py - cy).powi(2)
                        };
                        dist(a).total_cmp(&dist(b))
                    })
                })
        } else if let Some((mw, mh)) = mon_size {
            let dev_w = mw * native;
            let dev_h = mh * native;
            outputs
                .iter()
                .filter(|o| {
                    ((o.w_px as f32 - dev_w).abs() <= 4.0 && (o.h_px as f32 - dev_h).abs() <= 4.0)
                        || ((o.w_px as f32 - mw).abs() <= 4.0 && (o.h_px as f32 - mh).abs() <= 4.0)
                })
                .max_by_key(|o| o.primary)
                .or_else(|| outputs.iter().find(|o| o.primary))
                .or_else(|| outputs.first())
        } else {
            outputs
                .iter()
                .find(|o| o.primary)
                .or_else(|| outputs.first())
        }?;

        let density = chosen.px_per_mm.map(|d| {
            // Under XWayland with HiDPI scaling, xrandr may report logical points
            // matching `mon_size` rather than `mon_size * native`.
            if let Some((mw, mh)) = mon_size
                && native > 1.05
                && (chosen.w_px as f32 - mw * native).abs() > 4.0
                && (chosen.w_px as f32 - mw).abs() <= 4.0
                && (chosen.h_px as f32 - mh).abs() <= 4.0
            {
                d * native
            } else {
                d
            }
        });
        Some((chosen, density))
    }

    pub(super) fn query(
        ctx: &egui::Context,
        at: Option<(f64, f64)>,
        native: f32,
        mon_size: Option<(f32, f32)>,
    ) -> Option<DisplayProbe> {
        let (_, outputs) = probe_snapshot(ctx, true);
        let (o, px_per_mm) = pick(&outputs, at, native, mon_size)?;
        Some(DisplayProbe {
            id: o.hardware_id.clone(),
            name: Some(o.display_name.clone()),
            px_per_mm,
        })
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::DisplayProbe;
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CFUUIDBytes {
        b: [u8; 16],
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetDisplaysWithPoint(
            point: CGPoint,
            max: u32,
            displays: *mut u32,
            count: *mut u32,
        ) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayScreenSize(display: u32) -> CGSize;
        fn CGDisplayBounds(display: u32) -> CGRect;
        fn CGDisplayVendorNumber(display: u32) -> u32;
        fn CGDisplayModelNumber(display: u32) -> u32;
        fn CGDisplaySerialNumber(display: u32) -> u32;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFUUIDGetUUIDBytes(uuid: *const c_void) -> CFUUIDBytes;
        fn CFRelease(cf: *const c_void);
    }

    fn display_id(at: Option<(f64, f64)>) -> u32 {
        // SAFETY: plain CoreGraphics query with a buffer of one display.
        unsafe {
            let mut id = 0u32;
            let mut n = 0u32;
            let found = at.is_some_and(|(x, y)| {
                CGGetDisplaysWithPoint(CGPoint { x, y }, 1, &mut id, &mut n) == 0 && n > 0
            });
            if found { id } else { CGMainDisplayID() }
        }
    }

    /// Stable hardware identifier for `id`: the display's ColorSync UUID
    /// (persisting across ports, hubs and reboots), falling back to its
    /// vendor/model/serial triplet.
    fn hardware_id(id: u32) -> String {
        unsafe {
            let uuid = CGDisplayCreateUUIDFromDisplayID(id);
            if !uuid.is_null() {
                let b = CFUUIDGetUUIDBytes(uuid).b;
                CFRelease(uuid);
                return format!(
                    "mac:{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
                    b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                    b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15],
                );
            }
            format!(
                "mac:{:04x}-{:04x}-{:08x}",
                CGDisplayVendorNumber(id),
                CGDisplayModelNumber(id),
                CGDisplaySerialNumber(id),
            )
        }
    }

    /// Localized display name from `NSScreen.localizedName` (e.g.
    /// `"Built-in Retina Display"` or `"Studio Display"`).
    fn localized_name(display_id: u32) -> Option<String> {
        use objc2::msg_send;
        use objc2::rc::{Retained, autoreleasepool};
        use objc2::runtime::{AnyClass, AnyObject};
        use objc2_foundation::NSString;

        autoreleasepool(|_| unsafe {
            let cls = AnyClass::get(c"NSScreen")?;
            let screens: Option<Retained<AnyObject>> = msg_send![cls, screens];
            let screens = screens?;
            let count: usize = msg_send![&*screens, count];
            let key = NSString::from_str("NSScreenNumber");
            for i in 0..count {
                let screen: *mut AnyObject = msg_send![&*screens, objectAtIndex: i];
                if screen.is_null() {
                    continue;
                }
                let desc: *mut AnyObject = msg_send![screen, deviceDescription];
                if desc.is_null() {
                    continue;
                }
                let num: *mut AnyObject = msg_send![desc, objectForKey: &*key];
                if num.is_null() {
                    continue;
                }
                let sid: u32 = msg_send![num, unsignedIntValue];
                if sid == display_id {
                    let name: Option<Retained<NSString>> = msg_send![screen, localizedName];
                    if let Some(s) = name.map(|n| n.to_string()).filter(|s| !s.is_empty()) {
                        return Some(s);
                    }
                }
            }
            None
        })
    }

    /// The system's points to a millimetre on `id`.
    fn points_per_mm(id: u32) -> Option<f32> {
        // SAFETY: plain CoreGraphics queries.
        unsafe {
            let mm = CGDisplayScreenSize(id);
            let pt = CGDisplayBounds(id).size;
            if mm.width <= 0.0 || mm.height <= 0.0 {
                return None;
            }
            // (A display between 1.5 and 20 points a millimetre: 38 to
            // 500 an inch.)
            super::believable(pt.width / mm.width, pt.height / mm.height, 1.5, 20.0)
                .map(|v| v as f32)
        }
    }

    pub(super) fn query(at: Option<(f64, f64)>, native: f32) -> DisplayProbe {
        let id = display_id(at);
        DisplayProbe {
            id: hardware_id(id),
            name: localized_name(id),
            px_per_mm: points_per_mm(id).map(|p| p * native),
        }
    }
}

#[cfg(target_os = "windows")]
mod win {
    use super::{DisplayProbe, parse_edid};

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct MonitorInfoExW {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
        sz_device: [u16; 32],
    }
    #[repr(C)]
    struct DisplayDeviceW {
        cb: u32,
        device_name: [u16; 32],
        device_string: [u16; 128],
        state_flags: u32,
        device_id: [u16; 128],
        device_key: [u16; 128],
    }

    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    const MDT_RAW_DPI: i32 = 2;
    const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 1;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromPoint(pt: Point, flags: u32) -> isize;
        fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfoExW) -> i32;
        fn EnumDisplayDevicesW(
            device: *const u16,
            dev_num: u32,
            display_device: *mut DisplayDeviceW,
            flags: u32,
        ) -> i32;
    }
    #[link(name = "shcore")]
    unsafe extern "system" {
        fn GetDpiForMonitor(monitor: isize, kind: i32, x: *mut u32, y: *mut u32) -> i32;
    }

    fn decode_wstr(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len]).trim().to_string()
    }

    /// Look up the monitor's EDID in `HKLM\SYSTEM\CurrentControlSet\Enum\DISPLAY`
    /// from its `EnumDisplayDevicesW(..., EDD_GET_DEVICE_INTERFACE_NAME)` path
    /// (`\\?\DISPLAY#<HW_ID>#<INSTANCE>#{guid}`).
    fn read_registry_edid(interface_id: &str) -> Option<super::EdidInfo> {
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::null_mut;
        use windows_sys::Win32::System::Registry::{
            HKEY_LOCAL_MACHINE, RRF_RT_REG_BINARY, RegGetValueW,
        };

        let mut parts = interface_id.split('#');
        let prefix = parts.next()?;
        if !prefix.to_ascii_uppercase().ends_with("DISPLAY") {
            return None;
        }
        let hw_id = parts.next()?.trim();
        let instance = parts.next()?.trim();
        if hw_id.is_empty() || instance.is_empty() {
            return None;
        }
        let subkey: Vec<u16> = std::ffi::OsStr::new(&format!(
            r"SYSTEM\CurrentControlSet\Enum\DISPLAY\{hw_id}\{instance}\Device Parameters"
        ))
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
        let mut edid = [0u8; 256];
        let mut size = edid.len() as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey.as_ptr(),
                windows_sys::w!("EDID"),
                RRF_RT_REG_BINARY,
                null_mut(),
                edid.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != 0 || (size as usize) < 128 {
            return None;
        }
        parse_edid(&edid[..size as usize])
    }

    fn monitor_identity(sz_device: &[u16; 32]) -> (Option<String>, Option<String>) {
        unsafe {
            let mut dd: DisplayDeviceW = std::mem::zeroed();
            dd.cb = std::mem::size_of::<DisplayDeviceW>() as u32;
            if EnumDisplayDevicesW(sz_device.as_ptr(), 0, &mut dd, EDD_GET_DEVICE_INTERFACE_NAME)
                == 0
            {
                return (None, None);
            }
            let iface = decode_wstr(&dd.device_id);
            let friendly = decode_wstr(&dd.device_string);
            let friendly = (!friendly.is_empty()
                && !friendly.eq_ignore_ascii_case("Generic PnP Monitor"))
            .then_some(friendly);

            if let Some(edid) = read_registry_edid(&iface) {
                return (Some(edid.hardware_id), edid.model_name.or(friendly));
            }
            let hw_id = iface
                .split('#')
                .nth(1)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!("win:{s}"));
            (hw_id, friendly)
        }
    }

    pub(super) fn query(at: Option<(f64, f64)>) -> Option<DisplayProbe> {
        let (x, y) = at.unwrap_or((0.0, 0.0));
        // SAFETY: plain Win32 queries; the monitor handle isn't kept.
        unsafe {
            let m = MonitorFromPoint(
                Point {
                    x: x as i32,
                    y: y as i32,
                },
                MONITOR_DEFAULTTONEAREST,
            );
            if m == 0 {
                return None;
            }
            let mut info = MonitorInfoExW {
                cb_size: std::mem::size_of::<MonitorInfoExW>() as u32,
                rc_monitor: Rect {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
                rc_work: Rect {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
                dw_flags: 0,
                sz_device: [0; 32],
            };
            let (id, name) = if GetMonitorInfoW(m, &mut info) != 0 {
                let port = decode_wstr(&info.sz_device);
                let (hw_id, friendly) = monitor_identity(&info.sz_device);
                let id = hw_id.unwrap_or_else(|| format!("win:{port}"));
                (id, friendly)
            } else {
                ("default".to_string(), None)
            };
            let (mut dx, mut dy) = (0u32, 0u32);
            let px_per_mm = if GetDpiForMonitor(m, MDT_RAW_DPI, &mut dx, &mut dy) == 0 {
                super::believable(
                    dx as f64 / 25.4,
                    dy as f64 / 25.4,
                    40.0 / 25.4,
                    1000.0 / 25.4,
                )
                .map(|v| v as f32)
            } else {
                None
            };
            Some(DisplayProbe {
                id,
                name,
                px_per_mm,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Key, Vec2};
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use serde_json::json;

    fn studio() -> Harness<'static, Studio> {
        let mut h = Harness::builder()
            .with_size(Vec2::new(1400.0, 900.0))
            .with_step_dt(1.0 / 60.0)
            .build_ui_state(
                |ui, s: &mut Studio| s.frame(ui),
                Studio::with_file(None, None),
            );
        h.run_steps(2);
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40mm" height="20mm" viewBox="0 0 40 20">
            <rect id="a" x="0" y="0" width="40" height="20" fill="#aa0000"/></svg>"##;
        assert!(
            !h.state_mut()
                .run_tool("add_svg", &json!({ "svg": svg, "replace": true }))
                .is_error
        );
        h.state_mut().request_fit();
        h.run_steps(4);
        h
    }

    #[test]
    fn a_hundred_percent_is_a_millimetre_of_the_screen_for_each_of_the_design() {
        let mut h = studio();
        h.state_mut().zoom_to_percent(100.0, None);
        h.run_steps(1);
        let s = h.state();
        // (No display in a test: 96 of the system's points to an inch.)
        assert!(!s.screen_measured());
        assert!(
            (s.ws.view.scale - 96.0 / 25.4).abs() < 0.01,
            "{}",
            s.ws.view.scale
        );
        assert!((s.zoom_percent() - 100.0).abs() < 0.01);
    }

    #[test]
    fn a_zoom_key_goes_about_the_pointer_and_the_same_key_again_goes_back() {
        let mut h = studio();
        let before = h.state().ws.view;
        let rect = h.state().ws.canvas_rect;
        let at = rect.center() + Vec2::new(120.0, -60.0);
        h.hover_at(at);
        h.run_steps(2);
        let under = before.to_design(rect, at);
        h.key_press(Key::Num3);
        h.run_steps(2);
        assert!(
            (h.state().zoom_percent() - 600.0).abs() < 0.5,
            "{}",
            h.state().zoom_percent()
        );
        let v = h.state().ws.view;
        assert!(
            v.to_design(rect, at).dist(under) < 0.01,
            "the point under the pointer stays"
        );
        // 1 from there, then 1 again: back to the view before either.
        h.key_press(Key::Num1);
        h.run_steps(2);
        assert!((h.state().zoom_percent() - 100.0).abs() < 0.5);
        h.key_press(Key::Num1);
        h.run_steps(2);
        let after = h.state().ws.view;
        assert!(
            (after.scale - before.scale).abs() < 1e-4 && after.center.dist(before.center) < 1e-6
        );
        // 2 is the zoom Settings gives it.
        h.state_mut().prefs.zoom_keys[0] = 250;
        h.key_press(Key::Num2);
        h.run_steps(2);
        assert!((h.state().zoom_percent() - 250.0).abs() < 0.5);
    }

    #[test]
    fn view_actual_size_goes_to_a_hundred_percent() {
        let mut h = studio();
        h.state_mut().run_action(crate::commands::Action::ActualSize);
        h.run_steps(2);
        assert!((h.state().zoom_percent() - 100.0).abs() < 0.5);
    }

    #[test]
    fn the_status_bars_zoom_menu_sets_a_zoom_and_one_can_be_typed() {
        let mut h = studio();
        h.get_by_label("Zoom level").click();
        h.run_steps(2);
        h.get_by_role_and_label(egui::accesskit::Role::MenuItem, "400%")
            .click();
        h.run_steps(2);
        assert!((h.state().zoom_percent() - 400.0).abs() < 0.5);
        h.get_by_label("Zoom level").click();
        h.run_steps(2);
        let field = h.get_by_role(egui::accesskit::Role::TextInput);
        field.focus();
        h.run_steps(1);
        for _ in 0..4 {
            h.key_press(Key::Backspace);
        }
        h.run_steps(1);
        h.get_by_role(egui::accesskit::Role::TextInput)
            .type_text("150");
        h.run_steps(1);
        h.key_press(Key::Enter);
        h.run_steps(2);
        assert!(
            (h.state().zoom_percent() - 150.0).abs() < 0.5,
            "{}",
            h.state().zoom_percent()
        );
    }

    #[test]
    fn typed_zooms_are_read_with_or_without_their_percent_sign() {
        assert_eq!(parse_percent("300"), Some(300.0));
        assert_eq!(parse_percent(" 300 % "), Some(300.0));
        assert_eq!(parse_percent("2,5%"), Some(2.5));
        assert_eq!(parse_percent("-4"), None);
        assert_eq!(parse_percent("lots"), None);
        assert_eq!(fmt_percent(299.6), "300%");
        assert_eq!(fmt_percent(4.04), "4.0%");
    }

    #[test]
    fn a_display_measured_wrongly_isnt_believed() {
        assert!(believable(5.0, 5.1, 1.5, 20.0).is_some());
        assert!(
            believable(5.0, 7.0, 1.5, 20.0).is_none(),
            "pixels that aren't square"
        );
        assert!(
            believable(0.5, 0.5, 1.5, 20.0).is_none(),
            "a size no display has"
        );
    }

    #[test]
    fn manual_display_calibration_overrides_actual_size_per_monitor() {
        let mut h = studio();
        let key = h.state().monitor_key().to_string();
        h.state_mut()
            .prefs
            .display_calibration
            .insert(key.clone(), ScreenCalibration::Ppi(127.0));
        h.run_steps(1);
        assert!(h.state().screen_measured() && h.state().screen_calibrated());
        h.state_mut().zoom_to_percent(100.0, None);
        h.run_steps(1);
        assert!((h.state().ws.view.scale - 127.0 / 25.4).abs() < 0.01);
        assert!((h.state().zoom_percent() - 100.0).abs() < 0.01);

        // Restoring automatic removes the override.
        h.state_mut().prefs.display_calibration.remove(&key);
        h.run_steps(1);
        assert!(!h.state().screen_calibrated());
        h.state_mut().zoom_to_percent(100.0, None);
        h.run_steps(1);
        assert!((h.state().ws.view.scale - 96.0 / 25.4).abs() < 0.01);
    }

    #[test]
    fn measured_display_calibration_survives_display_scaling_changes() {
        let mut h = studio();
        // Simulate a MacBook display at 3456 backing pixels across 344 mm.
        {
            let s = h.state_mut();
            s.zoom.monitor_id = "mac:37D8832A-2D66-02CA-B9F7-8F30A301B230".into();
            s.zoom.device_per_mm = Some(3456.0 / 344.0);
            s.zoom.ppp = 2.0;
        }
        let mut prefs = h.state().prefs.clone();
        // A 100 mm on-screen ruler measured 98 mm on a real ruler -> +2.04% scale correction.
        h.state().calibrate_screen_in_prefs(&mut prefs, 100.0, 98.0);
        let key = h.state().monitor_key().to_string();
        assert!(
            matches!(prefs.display_calibration.get(&key), Some(ScreenCalibration::Scale(k)) if (*k - 100.0 / 98.0).abs() < 1e-4)
        );
        h.state_mut().prefs = prefs;
        h.state_mut().sync_display_calibration();

        // Now change macOS display scaling from 3456 to 2992 backing pixels across 344 mm:
        // effective points/mm must scale proportionally instead of staying stuck at 3456's PPI.
        h.state_mut().zoom.device_per_mm = Some(2992.0 / 344.0);
        let ppmm = h.state().zoom.points_per_mm();
        let expected = ((2992.0 / 344.0) * (100.0 / 98.0)) / 2.0;
        assert!((ppmm - expected).abs() < 1e-3, "got {ppmm}, expected {expected}");
    }

    #[test]
    fn edid_extracts_hardware_id_model_name_and_exact_millimetres() {
        let mut edid = [0u8; 128];
        edid[0..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
        // PnP ID "DEL" = (4 << 10) | (5 << 5) | 12 = 0x10AC
        edid[8..10].copy_from_slice(&0x10ACu16.to_be_bytes());
        edid[10..12].copy_from_slice(&0x41D2u16.to_le_bytes());
        edid[21] = 60; // 600 mm
        edid[22] = 34; // 340 mm
        // DTD 0 (54..72): 598 x 336 mm
        edid[54] = 0x02;
        edid[55] = 0x3a;
        edid[54 + 12] = (598 & 0xff) as u8;
        edid[54 + 13] = (336 & 0xff) as u8;
        edid[54 + 14] = (((598 >> 8) as u8) << 4) | ((336 >> 8) as u8);
        // Descriptor 1 (72..90): monitor name (0xFC) "DELL U2723QE\n"
        edid[72..77].copy_from_slice(&[0, 0, 0, 0xfc, 0]);
        edid[77..90].copy_from_slice(b"DELL U2723QE\n");
        // Descriptor 2 (90..108): serial string (0xFF) "ABC1234\n     "
        edid[90..95].copy_from_slice(&[0, 0, 0, 0xff, 0]);
        edid[95..108].copy_from_slice(b"ABC1234\n     ");

        let info = parse_edid(&edid).expect("valid EDID");
        assert_eq!(info.hardware_id, "edid:DEL-41d2-ABC1234");
        assert_eq!(info.model_name.as_deref(), Some("DELL U2723QE"));
        assert_eq!(
            (info.exact_w_mm, info.exact_h_mm),
            (Some(598.0), Some(336.0))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_xrandr_parses_dual_monitors_and_physical_density() {
        let sample = "\
Screen 0: minimum 320 x 200, current 3840 x 1080, maximum 16384 x 16384
eDP connected primary 1920x1080+1920+0 (normal left inverted right x axis y axis) 344mm x 194mm
HDMI-A-0 connected 1920x1080+0+0 (normal left inverted right x axis y axis) 598mm x 336mm
DP-1 disconnected (normal left inverted right x axis y axis)
";
        let outs = linux::parse_xrandr(sample);
        assert_eq!(outs.len(), 2);
        let (left, d_left) =
            linux::pick(&outs, Some((500.0, 500.0)), 1.0, Some((1920.0, 1080.0))).unwrap();
        assert_eq!(left.name, "HDMI-A-0");
        assert!((d_left.unwrap() - 3.2125).abs() < 0.02);

        let (right, d_right) =
            linux::pick(&outs, Some((2500.0, 500.0)), 1.0, Some((1920.0, 1080.0))).unwrap();
        assert_eq!(right.name, "eDP");
        assert!((d_right.unwrap() - 5.574).abs() < 0.02);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_edid_matches_monitor_across_ports_and_refines_cm_dimensions() {
        let mut edid = [0u8; 128];
        edid[0..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
        edid[8..10].copy_from_slice(&0x10ACu16.to_be_bytes());
        edid[10..12].copy_from_slice(&0x41D2u16.to_le_bytes());
        edid[12..16].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        edid[21] = 60;
        edid[22] = 34;
        edid[54] = 0x02;
        edid[55] = 0x3a;
        edid[54 + 12] = (598 & 0xff) as u8;
        edid[54 + 13] = (336 & 0xff) as u8;
        edid[54 + 14] = (((598 >> 8) as u8) << 4) | ((336 >> 8) as u8);

        let info = parse_edid(&edid).unwrap();
        let drm = [linux::DrmEdid {
            connector: "HDMI-A-1".into(),
            info,
        }];
        let (hw1, _, w, h) = linux::match_edid(&drm, "HDMI-1", 600.0, 340.0);
        assert_eq!(hw1.as_deref(), Some("edid:DEL-41d2-12345678"));
        assert_eq!((w, h), (598.0, 336.0));

        // Same monitor plugged into DP-2 keeps the exact same hardware ID.
        let drm_dp = [linux::DrmEdid {
            connector: "DP-2".into(),
            info: parse_edid(&edid).unwrap(),
        }];
        let (hw2, _, _, _) = linux::match_edid(&drm_dp, "DP-2", 600.0, 340.0);
        assert_eq!(hw1, hw2);
    }
}
