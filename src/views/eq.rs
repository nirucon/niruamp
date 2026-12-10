//! The EQ panel: a ten-band graphic equalizer with a preamp, in the spirit
//! of the classic EQ window (vertical sliders, a response curve, on/off,
//! presets). The audio side lives in `crate::eq`.
use crate::app::NiruampApp;
use crate::eq::{self, EqClient, EqSettings, EqStatus};
use crate::gui::{
    pos2, vec2, Align2, Color32, Context, FontId, Id, Key, Rect, RichText, Rounding, Sense, Shape,
    Stroke, Ui,
};
use crate::theme::Palette;
use crate::views::common::*;

/// The window's EQ state: the client of the helper and the focused slider
/// (0 is the preamp, 1 to 10 the bands).
pub(crate) struct EqPanel {
    pub(crate) client: EqClient,
    pub(crate) selected: usize,
}

impl EqPanel {
    /// Starts the client and brings the helper in line with the saved EQ:
    /// an active EQ is (re)applied after login, a flat one stops a helper
    /// that may still run. With the default (flat) EQ nothing starts.
    pub(crate) fn new(wake: crate::shell::Wake, saved: &EqSettings) -> Self {
        let client = EqClient::new(wake);
        client.apply(saved);
        Self {
            client,
            selected: 6,
        }
    }
}

const SLIDERS: usize = 11;

fn slider_value(eq: &EqSettings, i: usize) -> f32 {
    if i == 0 {
        eq.preamp
    } else {
        eq.bands[i - 1]
    }
}

fn slider_range(i: usize) -> (f32, f32) {
    if i == 0 {
        (eq::PREAMP_MIN, eq::PREAMP_MAX)
    } else {
        (eq::BAND_MIN, eq::BAND_MAX)
    }
}

fn fmt_db(v: f32) -> String {
    if v.abs() < eq::FLAT_EPSILON {
        "0".into()
    } else {
        format!("{v:+.1}")
    }
}

impl NiruampApp {
    /// Sets one slider (clamped, 0.5 dB steps), sends it live and marks the
    /// preset. `save` writes config.toml (not while a slider is dragged).
    fn eq_set(&mut self, i: usize, value: f32, save: bool) {
        let (lo, hi) = slider_range(i);
        let v = ((value * 2.0).round() / 2.0).clamp(lo, hi);
        let slot = if i == 0 {
            &mut self.prefs.eq.preamp
        } else {
            &mut self.prefs.eq.bands[i - 1]
        };
        let changed = (*slot - v).abs() > f32::EPSILON;
        *slot = v;
        if changed {
            self.prefs.eq.preset = self
                .prefs
                .eq
                .matching_preset()
                .unwrap_or("custom")
                .to_string();
            self.eq.client.apply(&self.prefs.eq);
        }
        if save && changed {
            self.eq_save();
        }
    }

    fn eq_save(&mut self) {
        let ctx = self.ctx.clone();
        self.update_prefs(&ctx);
    }

    /// Applies and saves after a discrete change (switch, preset, reset).
    fn eq_commit(&mut self) {
        self.eq.client.apply(&self.prefs.eq);
        self.eq_save();
    }

    pub(crate) fn eq_toggle(&mut self) {
        self.prefs.eq.enabled = !self.prefs.eq.enabled;
        self.eq_commit();
        self.toast(
            if self.prefs.eq.enabled {
                "Equalizer on"
            } else {
                "Equalizer off"
            },
            false,
        );
    }

    /// Keys of the EQ panel. Returns true when a key was taken.
    pub(crate) fn eq_keys(&mut self, ctx: &Context) -> bool {
        let pressed = |k: Key| ctx.input(|i| i.key_pressed(k));
        let sel = self.eq.selected.min(SLIDERS - 1);
        if pressed(Key::ArrowLeft) {
            self.eq.selected = sel.saturating_sub(1);
            return true;
        }
        if pressed(Key::ArrowRight) {
            self.eq.selected = (sel + 1).min(SLIDERS - 1);
            return true;
        }
        let step = [
            (Key::ArrowUp, 1.0),
            (Key::ArrowDown, -1.0),
            (Key::PageUp, 3.0),
            (Key::PageDown, -3.0),
        ]
        .into_iter()
        .find(|(k, _)| pressed(*k))
        .map(|(_, d)| d);
        if let Some(d) = step {
            let v = slider_value(&self.prefs.eq, sel);
            self.eq_set(sel, v + d, true);
            return true;
        }
        if pressed(Key::Delete) || pressed(Key::Backspace) || pressed(Key::Num0) {
            if ctx.input(|i| i.modifiers.shift) {
                self.prefs.eq.reset();
                self.eq_commit();
            } else {
                self.eq_set(sel, 0.0, true);
            }
            return true;
        }
        if pressed(Key::O) {
            self.eq_toggle();
            return true;
        }
        false
    }

    pub(crate) fn eq_ui(&mut self, ui: &mut Ui, _ctx: &Context) {
        let p = self.palette();
        let scale = self.prefs.scale;
        let s = move |v: f32| v * scale;
        ui.add_space(s(2.0));
        ui.horizontal(|ui| {
            // The power switch: a lit LED when on.
            let label = if self.prefs.eq.enabled { "ON" } else { "OFF" };
            let (r, resp) = ui.allocate_exact_size(vec2(s(46.0), s(18.0)), Sense::click());
            bevel_rect(
                &ui.painter(),
                r,
                if resp.hovered() {
                    p.surface_hi
                } else {
                    p.surface
                },
                &p,
            );
            let led = pos2(r.left() + s(9.0), r.center().y);
            let lit = self.prefs.eq.enabled;
            ui.painter()
                .circle_filled(led, s(3.5), if lit { p.led } else { p.led_dim });
            ui.painter().text(
                pos2(r.left() + s(16.0), r.center().y),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(s(9.5)),
                if lit { p.foreground } else { p.muted },
            );
            resp.draw_focus(&ui.painter(), r, &p);
            let resp = resp.on_hover_text("Equalizer on / off (O)");
            if resp.activated(ui) {
                self.eq_toggle();
            }
            ui.add_space(s(6.0));
            let current = self.prefs.eq.preset.clone();
            let mut chosen: Option<usize> = None;
            crate::gui::ComboBox::from_id_salt("eq-preset")
                .width(s(118.0))
                .selected_text(eq::preset_label(&current))
                .show_ui(ui, |ui| {
                    for (n, preset) in eq::PRESETS.iter().enumerate() {
                        if ui
                            .selectable_label(current == preset.key, preset.label)
                            .clicked()
                        {
                            chosen = Some(n);
                        }
                    }
                });
            if let Some(n) = chosen {
                self.prefs.eq.apply_preset(&eq::PRESETS[n]);
                // Choosing a curve means wanting to hear it.
                if !self.prefs.eq.is_flat() {
                    self.prefs.eq.enabled = true;
                }
                self.eq_commit();
            }
            if ui
                .button(RichText::new("AUTO GAIN").size(s(9.0)))
                .on_hover_text(
                    "Lower the preamp so the loudest boost stays below 0 dB (no clipping)",
                )
                .clicked()
            {
                let pre = self.prefs.eq.auto_preamp();
                self.eq_set(0, pre, true);
            }
            if ui
                .button(RichText::new("FLAT").size(s(9.0)))
                .on_hover_text("All bands and the preamp to 0 dB (Shift+Del)")
                .clicked()
            {
                self.prefs.eq.reset();
                self.eq_commit();
            }
        });
        let (status, color) = self.eq_status_line(&p);
        ui.label(RichText::new(status).size(s(9.0)).color(color));
        ui.add_space(s(4.0));
        let avail = ui.available_size();
        let hint_h = s(12.0);
        let (area, _) = ui.allocate_exact_size(
            vec2(avail.x, (avail.y - hint_h - s(2.0)).max(s(90.0))),
            Sense::hover(),
        );
        self.eq_board(ui, area, &p);
        ui.label(
            RichText::new(
                "←/→ band · ↑/↓ 1 dB · PgUp/PgDn 3 dB · Del band to 0 · Shift+Del flat · O on/off · double-click a slider resets it",
            )
            .size(s(8.0))
            .color(p.muted),
        );
    }

    fn eq_status_line(&self, p: &Palette) -> (String, Color32) {
        let eqs = &self.prefs.eq;
        match self.eq.client.status() {
            EqStatus::Unavailable(e) if eqs.active() => (format!("EQ unavailable: {e}"), p.warning),
            _ if !eqs.enabled => (
                "OFF · NPLAY's audio is untouched, nothing is loaded".into(),
                p.muted,
            ),
            _ if eqs.is_flat() => (
                "ON · flat: nothing is loaded until a band moves".into(),
                p.muted,
            ),
            EqStatus::Active { streams } => (
                match streams {
                    0 => "ACTIVE · waiting for NPLAY playback".to_string(),
                    1 => "ACTIVE · 1 NPLAY stream through the EQ".to_string(),
                    n => format!("ACTIVE · {n} NPLAY streams through the EQ"),
                },
                p.success,
            ),
            _ => ("starting the PipeWire filter".into(), p.muted),
        }
    }

    /// The display (response curve) and the sliders.
    fn eq_board(&mut self, ui: &mut Ui, area: Rect, p: &Palette) {
        let scale = self.prefs.scale;
        let s = move |v: f32| v * scale;
        let painter = ui.painter();
        inset_rect(&painter, area, p.panel, p);
        let inner = area.shrink(s(6.0));
        let on = self.prefs.eq.enabled;
        let live = if on { p.vis } else { p.disabled };
        // Columns: preamp, a dB scale, ten bands.
        let label_h = s(11.0);
        let curve_h = (inner.height() * 0.3).clamp(s(28.0), s(84.0));
        let curve = Rect::from_min_size(inner.min, vec2(inner.width(), curve_h));
        let sliders = Rect::from_min_max(pos2(inner.left(), curve.bottom() + s(6.0)), inner.max);
        let col_w = sliders.width() / (SLIDERS as f32 + 1.4);
        let x_of = |i: usize| -> f32 {
            // The scale column sits between the preamp and the bands.
            let slot = if i == 0 { 0.0 } else { i as f32 + 1.4 - 1.0 };
            sliders.left() + col_w * (slot + 0.5)
        };
        // The curve.
        inset_rect(&painter, curve, p.inset, p);
        let zero_y = curve.center().y;
        painter.line_segment(
            [
                pos2(curve.left() + 2.0, zero_y),
                pos2(curve.right() - 2.0, zero_y),
            ],
            Stroke::new(1.0_f32, p.border),
        );
        let lo_f: f32 = 20.0;
        let hi_f: f32 = 20000.0;
        let span = (hi_f / lo_f).ln();
        let to_x = |f: f32| curve.left() + 3.0 + (curve.width() - 6.0) * (f / lo_f).ln() / span;
        let to_y = |db: f32| {
            let half = curve.height() / 2.0 - 3.0;
            zero_y - (db / 15.0).clamp(-1.0, 1.0) * half
        };
        for (n, f) in eq::BANDS.iter().enumerate() {
            let x = to_x(*f);
            let c = if n + 1 == self.eq.selected {
                p.border_hi
            } else {
                p.border.gamma_multiply(0.6)
            };
            painter.line_segment(
                [pos2(x, curve.top() + 2.0), pos2(x, curve.bottom() - 2.0)],
                Stroke::new(1.0_f32, c),
            );
        }
        let points: Vec<_> = (0..=96)
            .map(|i| {
                let f = lo_f * (hi_f / lo_f).powf(i as f32 / 96.0);
                let db = if on {
                    eq::response_db(&self.prefs.eq, f)
                } else {
                    0.0
                };
                pos2(to_x(f), to_y(db))
            })
            .collect();
        painter.add(Shape::line(points, Stroke::new(s(1.5), live)));
        painter.text(
            pos2(curve.right() - s(4.0), curve.top() + s(2.0)),
            Align2::RIGHT_TOP,
            "±15 dB",
            FontId::proportional(s(7.5)),
            p.muted,
        );
        // The scale column.
        let track_top = sliders.top() + label_h;
        let track_bottom = sliders.bottom() - label_h;
        let scale_x = sliders.left() + col_w * 1.2;
        let band_y = |db: f32| {
            let t = (db - eq::BAND_MIN) / (eq::BAND_MAX - eq::BAND_MIN);
            track_bottom - (track_bottom - track_top) * t
        };
        for (db, text) in [(12.0, "+12"), (0.0, "0 dB"), (-12.0, "-12")] {
            painter.text(
                pos2(scale_x, band_y(db)),
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(s(7.5)),
                p.muted,
            );
        }
        // Faint guides at +12, +6, 0, -6, -12 across the bands.
        for db in [12.0, 6.0, 0.0, -6.0, -12.0] {
            let y = band_y(db);
            painter.line_segment(
                [
                    pos2(x_of(1) - col_w * 0.45, y),
                    pos2(x_of(10) + col_w * 0.45, y),
                ],
                Stroke::new(
                    1.0_f32,
                    if db == 0.0 {
                        p.border
                    } else {
                        p.border.gamma_multiply(0.45)
                    },
                ),
            );
        }
        let wheel = ui.input(|i| i.scroll_delta.y);
        let pointer = ui.input(|i| i.pointer.interact_pos());
        for i in 0..SLIDERS {
            let x = x_of(i);
            let (lo, hi) = slider_range(i);
            let value = slider_value(&self.prefs.eq, i);
            let y_of = |db: f32| {
                let t = (db - lo) / (hi - lo);
                track_bottom - (track_bottom - track_top) * t
            };
            let hit = Rect::from_min_max(
                pos2(x - col_w * 0.45, track_top - s(4.0)),
                pos2(x + col_w * 0.45, track_bottom + s(4.0)),
            );
            let resp = ui.interact(hit, Id::new(("eq-slider", i)), Sense::click_and_drag());
            let selected = self.eq.selected == i;
            // Groove, fill from 0 dB, thumb.
            let groove =
                Rect::from_min_max(pos2(x - s(2.5), track_top), pos2(x + s(2.5), track_bottom));
            inset_rect(&painter, groove, p.inset, p);
            let y0 = y_of(0.0);
            let yv = y_of(value);
            if (yv - y0).abs() > 0.5 {
                let fill = Rect::from_min_max(
                    pos2(groove.left() + 1.0, yv.min(y0)),
                    pos2(groove.right() - 1.0, yv.max(y0)),
                );
                painter.rect_filled(
                    fill,
                    Rounding::same(1.0),
                    if value > 0.0 {
                        live
                    } else {
                        live.gamma_multiply(0.55)
                    },
                );
            }
            let thumb = Rect::from_center_size(
                pos2(x, yv),
                vec2((col_w * 0.62).clamp(s(12.0), s(26.0)), s(9.0)),
            );
            bevel_rect(
                &painter,
                thumb,
                if resp.hovered() || resp.dragged() {
                    p.surface_hi
                } else {
                    p.surface
                },
                p,
            );
            painter.line_segment(
                [
                    pos2(thumb.left() + 3.0, thumb.center().y),
                    pos2(thumb.right() - 3.0, thumb.center().y),
                ],
                Stroke::new(1.0_f32, if selected { p.accent } else { p.muted }),
            );
            // The value above, the frequency below.
            painter.text(
                pos2(x, sliders.top()),
                Align2::CENTER_TOP,
                fmt_db(value),
                FontId::proportional(s(7.5)),
                if selected { p.accent } else { p.muted },
            );
            let name = if i == 0 {
                "PRE"
            } else {
                eq::BAND_LABELS[i - 1]
            };
            painter.text(
                pos2(x, sliders.bottom()),
                Align2::CENTER_BOTTOM,
                name,
                FontId::proportional(s(8.5)),
                if selected { p.foreground } else { p.muted },
            );
            if selected {
                painter.rect_stroke(
                    Rect::from_min_max(
                        pos2(x - col_w * 0.46, sliders.top() - 1.0),
                        pos2(x + col_w * 0.46, sliders.bottom() + 1.0),
                    ),
                    Rounding::same(2.0),
                    Stroke::new(1.0_f32, p.border_hi.gamma_multiply(0.7)),
                );
            }
            let resp = resp.on_hover_text(if i == 0 {
                "Preamp: lowers or raises everything before the bands".to_string()
            } else {
                format!("{} Hz", eq::BAND_LABELS[i - 1].replace('K', "000"))
            });
            if resp.double_clicked() {
                self.eq.selected = i;
                self.eq_set(i, 0.0, true);
                continue;
            }
            if resp.dragged() || resp.clicked() {
                self.eq.selected = i;
                if let Some(pos) = pointer {
                    let t = ((track_bottom - pos.y) / (track_bottom - track_top).max(1.0))
                        .clamp(0.0, 1.0);
                    let v = lo + (hi - lo) * t;
                    // Saved when the drag ends; live meanwhile.
                    self.eq_set(i, v, resp.clicked());
                }
            }
            if resp.drag_stopped() {
                self.eq_save();
            }
            if resp.hovered() && wheel != 0.0 {
                self.eq.selected = i;
                let v = slider_value(&self.prefs.eq, i);
                self.eq_set(i, v + 0.5 * wheel.signum(), true);
            }
        }
    }
}
