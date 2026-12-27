//! The settings dialog. Everything applies at once, so there is nothing to save or cancel.

use crate::{icons, theme, widgets};
use egui::{Align, Color32, Layout, Margin, RichText, Ui, Vec2};
use peek_store::{Settings, Theme};
use std::path::{Path, PathBuf};

const WIDTH: f32 = 540.0;
/// Header and footer, and some air around the dialog: what the body cannot use of the window.
const CHROME: f32 = 190.0;

#[derive(Default)]
pub struct Output {
    pub changed: bool,
    pub close: bool,
    pub about: bool,
    pub pick_recordings: bool,
    pub open_recordings: bool,
    pub open_logs: bool,
}

/// `build` is the quiet line at the bottom; `updates` draws the update status and its buttons.
pub fn show(
    ctx: &egui::Context,
    s: &mut Settings,
    recordings: &Path,
    logs: Option<&PathBuf>,
    build: &str,
    updates: impl FnOnce(&mut Ui),
) -> Output {
    let mut out = Output::default();
    let modal = egui::Modal::new(egui::Id::unique("settings"))
        .backdrop_color(Color32::from_black_alpha(120))
        .frame(egui::Frame::window(&ctx.global_style()).inner_margin(Margin::ZERO).corner_radius(12))
        .show(ctx, |ui| {
            ui.set_width(WIDTH);
            egui::Frame::new().inner_margin(Margin { left: 20, right: 12, top: 16, bottom: 12 }).show(ui, |ui| {
                ui.horizontal(|ui| {
                    widgets::icon_tile(ui, icons::GEAR, 40.0);
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(RichText::new("Settings").font(theme::semibold(17.0)).strong());
                        ui.label(RichText::new("Changes apply right away").weak());
                    });
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        out.close = widgets::icon_button(ui, icons::X, "Close (Esc)").clicked();
                    });
                });
            });
            ui.add(egui::Separator::default().spacing(0.0));

            let room = (ctx.content_rect().height() - CHROME).max(160.0);
            egui::ScrollArea::vertical().max_height(room).show(ui, |ui| {
                egui::Frame::new().inner_margin(Margin { left: 20, right: 20, top: 14, bottom: 18 }).show(ui, |ui| {
                    body(ui, s, recordings, updates, &mut out);
                });
            });

            ui.add(egui::Separator::default().spacing(0.0));
            egui::Frame::new().inner_margin(Margin::symmetric(20, 12)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    out.about = widgets::ghost_button(ui, icons::INFO, "About Peek").clicked();
                    if let Some(dir) = logs {
                        out.open_logs = widgets::ghost_button(ui, icons::FOLDER_OPEN, "Log folder")
                            .on_hover_text(dir.display().to_string())
                            .clicked();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(build).small().weak());
                    });
                });
            });
        });
    out.close |= modal.should_close();
    out
}

fn body(ui: &mut Ui, s: &mut Settings, recordings: &Path, updates: impl FnOnce(&mut Ui), out: &mut Output) {
    section(ui, "Appearance", |ui| {
        widgets::setting_row(ui, "Theme", "System matches this computer.", 200.0, |ui| {
            let options = [(Theme::System, "System"), (Theme::Light, "Light"), (Theme::Dark, "Dark")];
            if widgets::segmented(ui, &mut s.theme, &options) {
                theme::apply_preference(ui.ctx(), s.theme);
                out.changed = true;
            }
        });
    });
    ui.add_space(12.0);
    section(ui, "Sessions", |ui| {
        out.changed |= widgets::toggle_row(
            ui,
            "Send system keys to the remote computer",
            "Windows key, Alt+Tab and Print Screen, while a session has focus.",
            &mut s.grab_keyboard,
        );
        widgets::row_divider(ui);
        out.changed |= widgets::toggle_row(
            ui,
            "Show the toolbar handle",
            &format!(
                "At the edge of the remote screen. {} works either way.",
                if cfg!(target_os = "macos") { "Control+Option+Home" } else { "Ctrl+Alt+Home" }
            ),
            &mut s.toolbar.handle,
        );
        widgets::row_divider(ui);
        out.changed |= widgets::toggle_row(
            ui,
            "Show connection statistics",
            "In sessions you open from now on.",
            &mut s.show_stats,
        );
    });
    ui.add_space(12.0);
    section(ui, "Recordings", |ui| {
        let path = recordings.display().to_string();
        widgets::setting_row(ui, "Folder", &path, 150.0, |ui| {
            out.pick_recordings = widgets::secondary_button(ui, "Change…", Vec2::new(84.0, 30.0)).clicked();
            out.open_recordings = widgets::icon_button(ui, icons::FOLDER_OPEN, "Open the folder").clicked();
        });
    });
    ui.add_space(12.0);
    section(ui, "Updates", |ui| {
        out.changed |= widgets::toggle_row(
            ui,
            "Check for updates automatically",
            "Asks GitHub once a day, when Peek starts. Nothing is downloaded until you choose to update.",
            &mut s.check_updates,
        );
        widgets::row_divider(ui);
        egui::Frame::new().inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            updates(ui);
        });
    });
}

/// A caption over a card of rows.
fn section(ui: &mut Ui, title: &str, rows: impl FnOnce(&mut Ui)) {
    widgets::caption(ui, title);
    let v = ui.visuals();
    egui::Frame::new()
        .fill(v.faint_bg_color.gamma_multiply(0.5))
        .stroke(v.widgets.noninteractive.bg_stroke)
        .corner_radius(8)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            rows(ui);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect};

    fn frame(ctx: &egui::Context, s: &mut Settings, events: Vec<Event>) -> Output {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 900.0));
        let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
        let mut out = Output::default();
        let mut full = ctx.run_ui(input, |ui| {
            out = show(ui.ctx(), s, Path::new("recordings"), None, "build", |_| {});
        });
        full.textures_delta.clear();
        out
    }

    #[test]
    fn a_row_flips_its_switch_and_escape_closes() {
        let ctx = egui::Context::default();
        theme::install(&ctx, Theme::Dark);
        let mut s = Settings::default();
        for _ in 0..3 {
            let out = frame(&ctx, &mut s, vec![]);
            assert!(!out.changed && !out.close, "opening it changes nothing");
        }
        // Down the middle of the dialog, over the text: only the switches react.
        let before = s.clone();
        let mut flips = 0;
        let mut last = [before.grab_keyboard, before.toolbar.handle, before.show_stats, before.check_updates];
        // The fonts, and with them the height, differ per system; a click outside would close it.
        let dialog = ctx.memory(|m| m.area_rect(egui::Id::unique("settings"))).expect("the dialog is open");
        for y in (dialog.top() as i32 + 8..dialog.bottom() as i32 - 8).step_by(8) {
            let pos = Pos2::new(420.0, y as f32);
            let press = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            frame(&ctx, &mut s, vec![Event::PointerMoved(pos)]);
            frame(&ctx, &mut s, vec![press(true)]);
            let out = frame(&ctx, &mut s, vec![press(false)]);
            let now = [s.grab_keyboard, s.toolbar.handle, s.show_stats, s.check_updates];
            let n = now.iter().zip(&last).filter(|(a, b)| a != b).count();
            assert_eq!(n, out.changed as usize, "at y = {y}");
            assert!(!out.close);
            flips |= now.iter().zip(&last).enumerate().fold(0, |m, (i, (a, b))| m | (((a != b) as u8) << i));
            last = now;
        }
        assert_eq!(flips, 0b1111, "every switch was reached");
        assert_eq!((s.theme, &s.recordings_dir), (before.theme, &before.recordings_dir));

        let esc = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        assert!(frame(&ctx, &mut s, vec![esc]).close);
    }
}
