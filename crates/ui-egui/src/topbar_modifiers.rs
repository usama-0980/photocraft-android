//! Touch-friendly topbar controls for Android:
//! - Toggleable `Shift`, `Ctrl`, `Alt` modifier buttons (hidden when a hardware keyboard is attached).
//! - Quick mobile `Panels` toggle state and `TitleBar` cache key bits.

use egui::{Color32, CornerRadius, Modifiers, Stroke, Ui, WidgetText, vec2};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static HARDWARE_KEYBOARD: AtomicBool = AtomicBool::new(false);
static PANELS_HIDDEN_MOBILE: AtomicBool = AtomicBool::new(false);

pub static SHIFT_ACTIVE: AtomicBool = AtomicBool::new(false);
pub static CTRL_ACTIVE: AtomicBool = AtomicBool::new(false);
pub static ALT_ACTIVE: AtomicBool = AtomicBool::new(false);

static LAST_COMBINED: Mutex<Option<Modifiers>> = Mutex::new(None);

/// Whether a hardware keyboard is attached (supplied by the Android shell).
pub fn hardware_keyboard_connected() -> bool {
    HARDWARE_KEYBOARD.load(Ordering::Relaxed)
}

/// Updates whether a hardware keyboard is currently attached.
pub fn set_hardware_keyboard_connected(connected: bool) {
    HARDWARE_KEYBOARD.store(connected, Ordering::Relaxed);
}

/// Whether panels are hidden via the mobile quick-toggle button.
pub fn panels_hidden_mobile() -> bool {
    PANELS_HIDDEN_MOBILE.load(Ordering::Relaxed)
}

/// Sets the mobile panel-hide toggle.
pub fn set_panels_hidden_mobile(hidden: bool) {
    PANELS_HIDDEN_MOBILE.store(hidden, Ordering::Relaxed);
}

/// Compact bitmask of all topbar toggle states for `region_versions::title_bar`.
pub fn version_bits() -> u8 {
    let mut bits = 0u8;
    if SHIFT_ACTIVE.load(Ordering::Relaxed) {
        bits |= 1 << 0;
    }
    if CTRL_ACTIVE.load(Ordering::Relaxed) {
        bits |= 1 << 1;
    }
    if ALT_ACTIVE.load(Ordering::Relaxed) {
        bits |= 1 << 2;
    }
    if PANELS_HIDDEN_MOBILE.load(Ordering::Relaxed) {
        bits |= 1 << 3;
    }
    if HARDWARE_KEYBOARD.load(Ordering::Relaxed) {
        bits |= 1 << 4;
    }
    bits
}

/// Returns the active modifier flags from the touch topbar toggles.
pub fn active_modifiers() -> Modifiers {
    let shift = SHIFT_ACTIVE.load(Ordering::Relaxed);
    let ctrl = CTRL_ACTIVE.load(Ordering::Relaxed);
    let alt = ALT_ACTIVE.load(Ordering::Relaxed);
    Modifiers { alt, ctrl, shift, mac_cmd: false, command: ctrl }
}

/// Merges active topbar modifier toggles into `raw` without mutating `physical`.
pub fn apply_to_raw_input(physical: &Modifiers, raw: &mut egui::RawInput) {
    let top = active_modifiers();
    let combined = Modifiers {
        alt: physical.alt || top.alt,
        ctrl: physical.ctrl || top.ctrl,
        shift: physical.shift || top.shift,
        mac_cmd: false,
        command: physical.command || top.ctrl,
    };

    for event in &mut raw.events {
        match event {
            egui::Event::PointerButton { modifiers, .. }
            | egui::Event::MouseWheel { modifiers, .. }
            | egui::Event::Key { modifiers, .. } => {
                modifiers.alt |= combined.alt;
                modifiers.ctrl |= combined.ctrl;
                modifiers.shift |= combined.shift;
                modifiers.mac_cmd |= combined.mac_cmd;
                modifiers.command |= combined.command;
            }
            _ => {}
        }
    }

    let changed = LAST_COMBINED.lock().is_ok_and(|mut last| {
        if *last != Some(combined) {
            *last = Some(combined);
            true
        } else {
            false
        }
    });

    if changed {
        raw.events.push(egui::Event::ModifiersChanged(combined));
    }
}

/// What quick actions were clicked in the Android title bar this pass.
#[derive(Clone, Copy, Default)]
pub struct QuickBarClicks {
    pub undo: bool,
    pub redo: bool,
    pub toggle_panels: bool,
}

/// Renders compact mobile Undo/Redo, Panel-Hide, and Shift/Ctrl/Alt modifier toggles.
pub fn render_mobile_controls(ui: &mut Ui) -> QuickBarClicks {
    let mut clicks = QuickBarClicks::default();
    ui.spacing_mut().item_spacing.x = 4.0;
    ui.spacing_mut().button_padding = vec2(7.0, 3.0);

    // Note: TitleBar trailing slot typically uses right-to-left or trailing layout; render
    // explicitly inside a compact horizontal row so button order is always predictable.
    ui.horizontal(|ui| {
        if !hardware_keyboard_connected() {
            render_toggle_button(ui, "⇧", &SHIFT_ACTIVE, "Shift");
            render_toggle_button(ui, "⌃", &CTRL_ACTIVE, "Ctrl");
            render_toggle_button(ui, "⌥", &ALT_ACTIVE, "Alt");
        }
        if render_action_button(ui, "↶", "Undo").clicked() {
            clicks.undo = true;
        }
        if render_action_button(ui, "↷", "Redo").clicked() {
            clicks.redo = true;
        }
        let panels_hidden = panels_hidden_mobile();
        if render_state_button(ui, "⊞", panels_hidden, "Hide/Show Panels").clicked() {
            set_panels_hidden_mobile(!panels_hidden);
            clicks.toggle_panels = true;
            ui.ctx().request_repaint();
        }
    });
    clicks
}

fn render_toggle_button(ui: &mut Ui, label: &str, state: &AtomicBool, hint: &str) {
    let active = state.load(Ordering::Relaxed);
    let resp = render_state_button(ui, label, active, hint);
    if resp.clicked() {
        state.store(!active, Ordering::Relaxed);
        ui.ctx().request_repaint();
    }
}

fn render_state_button(ui: &mut Ui, label: &str, active: bool, hint: &str) -> egui::Response {
    let visuals = ui.visuals();
    let (bg_fill, fg_color) = if active { (visuals.selection.bg_fill, Color32::WHITE) } else { (Color32::TRANSPARENT, visuals.widgets.inactive.fg_stroke.color) };
    let text = WidgetText::from(label).color(fg_color);
    let btn = egui::Button::new(text).fill(bg_fill).stroke(Stroke::NONE).corner_radius(CornerRadius::same(4)).frame(active);
    ui.add(btn).on_hover_text(hint)
}

fn render_action_button(ui: &mut Ui, label: &str, hint: &str) -> egui::Response {
    let fg_color = ui.visuals().widgets.inactive.fg_stroke.color;
    let text = WidgetText::from(label).color(fg_color);
    let btn = egui::Button::new(text).fill(Color32::TRANSPARENT).stroke(Stroke::NONE).corner_radius(CornerRadius::same(4)).frame(false);
    ui.add(btn).on_hover_text(hint)
}
