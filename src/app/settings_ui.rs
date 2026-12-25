//! The settings page and subtitle settings.

use super::*;

/// What a click on the Settings page asks for.
pub(super) enum SettingsChange {
    MakeDefault,
    List(tags::ListChange),
}

/// The tag sets the Settings page edits.
pub(super) struct TagSets<'a> {
    /// The tag list.
    pub(super) list: &'a std::collections::BTreeSet<String>,
    /// The current folder's tags.
    pub(super) folder: &'a std::collections::BTreeSet<String>,
    /// The tag being typed for the list.
    pub(super) input: &'a mut String,
}

/// A tab of Settings other than Keybinds.
pub(super) fn settings_ui(
    ui: &mut egui::Ui,
    tab: SettingsTab,
    settings: &mut Settings,
    sets: TagSets<'_>,
    is_default: bool,
    subtitles: SubtitleUi<'_>,
    palette: &ommata_ui::theme::Palette,
) -> Option<SettingsChange> {
    let TagSets {
        list,
        folder,
        input: list_input,
    } = sets;
    ui.spacing_mut().interact_size.y = 20.0;
    ui.spacing_mut().slider_width = 160.0;
    let hint = |ui: &mut egui::Ui, text: &str| {
        ui.label(egui::RichText::new(text).color(palette.muted).size(12.0));
    };
    let mut change = None;
    match tab {
        SettingsTab::General => {
            ui.label(egui::RichText::new("Default app").strong());
            if is_default {
                ui.horizontal(|ui| {
                    // Drawn, since not every font has a check mark.
                    let (rect, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                    paint_icon(ui.painter(), Icon::Check, rect.center(), palette.accent);
                    ui.label("Ommata is default");
                });
            } else {
                ui.horizontal(|ui| {
                    ui.label("Ommata is not default");
                    if hand(ui.button("Set Ommata as default")).clicked() {
                        change = Some(SettingsChange::MakeDefault);
                    }
                });
            }
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Updates").strong());
            hand(ui.checkbox(
                &mut settings.check_updates,
                "Check for updates when Ommata opens",
            ));
            hint(
                ui,
                "Asks GitHub for the newest version number; nothing else is sent.",
            );
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Compare").strong());
            hand(ui.checkbox(
                &mut settings.compare_step_both,
                "Arrow keys move both sides to their next file",
            ));
            hint(
                ui,
                "Otherwise only the side under the pointer. Ctrl+arrow does the other.",
            );
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Annotation tools").strong());
            hand(ui.checkbox(&mut settings.tool_labels, "Show text next to the icons"));
            hint(ui, "Off shows only icons; hover one for its name.");
        }
        SettingsTab::Tags => {
            ui.label(egui::RichText::new("Quick tags").strong());
            hint(
                ui,
                "Its key adds or removes the tag; / to nest. Change keys in Keybinds.",
            );
            egui::Grid::new("quick-tags")
                .num_columns(4)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    let names = quick_tag_keys(&settings.keys);
                    // Numbered down the left column, then down the right.
                    let rows = settings.quick_tags.len().div_ceil(2);
                    let order = (0..rows).flat_map(|row| [row, row + rows]);
                    for (cell, index) in order.enumerate() {
                        let Some(tag) = settings.quick_tags.get_mut(index) else {
                            ui.end_row();
                            continue;
                        };
                        let key = egui::RichText::new(&names[index])
                            .monospace()
                            .color(palette.accent);
                        ui.add_sized([48.0, 24.0], egui::Label::new(key));
                        let field = tags::TagField {
                            width: 170.0,
                            focus: false,
                            hint: "",
                            clear: false,
                        };
                        let id = Id::unique(("quick tag", index));
                        field.show(ui, id, tag, list, &Default::default());
                        if cell % 2 == 1 {
                            ui.end_row();
                        }
                    }
                });
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Tag list").strong());
            if let Some(list_change) = tags::list_editor(ui, list, list_input, palette) {
                change = Some(SettingsChange::List(list_change));
            }
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Folder tags").strong());
            tags::folder_list(ui, folder, palette);
        }
        SettingsTab::Video => {
            ui.label(egui::RichText::new("Seek bar").strong());
            hand(ui.checkbox(&mut settings.waveform, "Show audio waveform"));
            ui.add_enabled_ui(settings.waveform, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Style");
                    hand(ui.selectable_value(&mut settings.wave_filled, false, "Bars"));
                    hand(ui.selectable_value(&mut settings.wave_filled, true, "Filled"));
                });
                egui::Grid::new("wave-settings")
                    .num_columns(2)
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Min height");
                        ui.add(
                            egui::Slider::new(&mut settings.wave_min, 1.0..=40.0)
                                .suffix(" px")
                                .max_decimals(0),
                        );
                        ui.end_row();
                        ui.label("Max height");
                        ui.add(
                            egui::Slider::new(&mut settings.wave_max, 2.0..=40.0)
                                .suffix(" px")
                                .max_decimals(0),
                        );
                        ui.end_row();
                        ui.label("Smoothing");
                        ui.add(
                            egui::Slider::new(&mut settings.wave_smooth, 0.0..=1.0).max_decimals(2),
                        );
                        ui.end_row();
                    });
            });
            ui.add_space(12.0);
            ui.label(egui::RichText::new("Subtitles").strong());
            subtitle_settings(ui, settings, subtitles, palette);
        }
        SettingsTab::Slideshow => {
            ui.label(egui::RichText::new("Order").strong());
            hand(ui.radio_value(
                &mut settings.slideshow_order,
                SlideshowOrder::Sequential,
                "Sequential",
            ));
            hint(
                ui,
                "By date modified, starting from the open file and going round.",
            );
            hand(ui.radio_value(
                &mut settings.slideshow_order,
                SlideshowOrder::Random,
                "Random",
            ));
            hint(
                ui,
                "Every file once, in a new order, before any comes again.",
            );
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Timing").strong());
            ui.horizontal(|ui| {
                ui.label("Each photo stays for");
                ui.add(
                    egui::Slider::new(&mut settings.slideshow_seconds, 1.0..=60.0)
                        .suffix(" s")
                        .max_decimals(0),
                );
            });
            hint(ui, "A video plays to its end before the next file.");
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Transition").strong());
            ui.horizontal(|ui| {
                for (transition, name) in SlideshowTransition::ALL {
                    hand(ui.selectable_value(&mut settings.slideshow_transition, transition, name));
                }
            });
            let takes_time = settings.slideshow_transition != SlideshowTransition::Cut;
            ui.add_enabled_ui(takes_time, |ui| {
                ui.horizontal(|ui| {
                    ui.label("It takes");
                    ui.add(
                        egui::Slider::new(&mut settings.slideshow_transition_seconds, 0.2..=5.0)
                            .suffix(" s")
                            .max_decimals(1),
                    );
                });
            });
            ui.add_space(10.0);
            ui.label(egui::RichText::new("Background").strong());
            ui.horizontal(|ui| {
                ui.label("Colour around the picture");
                rgb_button(
                    ui,
                    &mut settings.slideshow_background,
                    "Background colour",
                    palette,
                );
            });
            ui.add_space(10.0);
            hint(
                ui,
                "To leave, press Esc, or move the pointer to the top for a close button.",
            );
        }
        SettingsTab::Keybinds => {}
    }
    change
}

/// What Settings' subtitle section needs besides the settings.
pub(super) struct SubtitleUi<'a> {
    /// The font family the chosen subtitle font draws in now.
    pub(super) family: FontFamily,
    /// The search in the font list.
    pub(super) search: &'a mut String,
}

/// The font egui's subtitle family (`fonts::FAMILY`) holds. A font set in
/// one pass is usable from the next, so drawing keeps to the font it had
/// until then.
#[derive(Default)]
pub(super) struct SubtitleFont {
    /// The font the family holds now.
    pub(super) active: Option<String>,
    /// The font set this pass.
    pub(super) pending: Option<String>,
    /// A font that couldn't be loaded, not tried again.
    pub(super) failed: Option<String>,
}

impl SubtitleFont {
    /// Load `wanted` (a fontconfig family; empty for egui's own) into the
    /// subtitle family once the font list is in.
    pub(super) fn update(&mut self, ctx: &egui::Context, wanted: &str) {
        if let Some(font) = self.pending.take() {
            self.active = Some(font);
        }
        if wanted.is_empty()
            || self.active.as_deref() == Some(wanted)
            || self.failed.as_deref() == Some(wanted)
        {
            return;
        }
        let Some(installed) = fonts::installed(ctx) else {
            return;
        };
        let loaded = installed
            .iter()
            .find(|font| font.family == wanted)
            .ok_or_else(|| "not installed".to_string())
            .and_then(|font| fonts::definitions(font).map_err(|error| error.to_string()));
        match loaded {
            Ok(definitions) => {
                ctx.set_fonts(definitions);
                self.pending = Some(wanted.to_string());
            }
            Err(error) => {
                eprintln!("ommata: subtitle font {wanted}: {error}");
                self.failed = Some(wanted.to_string());
            }
        }
    }

    /// The family to draw subtitles set in `wanted` with this pass.
    pub(super) fn family(&self, wanted: &str) -> FontFamily {
        if !wanted.is_empty() && self.active.as_deref() == Some(wanted) {
            FontFamily::Name(fonts::FAMILY.into())
        } else {
            FontFamily::Proportional
        }
    }
}

/// `[r, g, b]` as a colour.
pub(super) fn rgb([red, green, blue]: [u8; 3]) -> Color32 {
    Color32::from_rgb(red, green, blue)
}

/// The colour picker for a colour kept as `[r, g, b]`.
fn rgb_button(
    ui: &mut egui::Ui,
    color: &mut [u8; 3],
    tip: &str,
    palette: &ommata_ui::theme::Palette,
) {
    let mut picked = rgb(*color);
    color_button(ui, &mut picked, tip, palette);
    *color = [picked.r(), picked.g(), picked.b()];
}

/// Text subtitle `text` laid out at `size` px in `family`, centred, wrapping
/// at `wrap`.
pub(super) fn subtitle_galley(
    painter: &egui::Painter,
    text: &str,
    size: f32,
    wrap: f32,
    settings: &Settings,
    family: FontFamily,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(
        text.to_string(),
        FontId::new(size, family),
        rgb(settings.subtitle_color),
        wrap,
    );
    job.halign = egui::Align::Center;
    painter.layout_job(job)
}

/// Paint a subtitle `galley` of `size` px into `placed`: its box, its
/// outline, then the text.
pub(super) fn paint_subtitle(
    painter: &egui::Painter,
    placed: Rect,
    galley: Arc<egui::Galley>,
    size: f32,
    settings: &Settings,
) {
    // A centred job lays out around x = 0.
    let origin = pos2(placed.center().x, placed.top());
    if settings.subtitle_background > 0.0 {
        let pad = size * 0.25;
        painter.rect_filled(
            placed.expand2(vec2(pad * 1.6, pad)),
            CornerRadius::same(4),
            Color32::from_black_alpha((settings.subtitle_background * 255.0).round() as u8),
        );
    }
    if settings.subtitle_outline > 0.0 {
        let width = (size * 0.08).clamp(1.5, 3.5) * settings.subtitle_outline;
        let outline = rgb(settings.subtitle_outline_color);
        for step in 0..12 {
            let angle = step as f32 * std::f32::consts::TAU / 12.0;
            let shift = vec2(angle.cos(), angle.sin()) * width;
            painter.galley_with_override_text_color(origin + shift, galley.clone(), outline);
        }
    }
    painter.galley(origin, galley, Color32::WHITE);
}

/// Settings' subtitle section: font, size, colours, outline and box, with
/// a preview of a line drawn the way the player draws it.
pub(super) fn subtitle_settings(
    ui: &mut egui::Ui,
    settings: &mut Settings,
    subtitles: SubtitleUi<'_>,
    palette: &ommata_ui::theme::Palette,
) {
    egui::Grid::new("subtitle-settings")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .show(ui, |ui| {
            ui.label("Font");
            font_picker(ui, &mut settings.subtitle_font, subtitles.search);
            ui.end_row();
            ui.label("Size");
            ui.add(
                egui::Slider::new(&mut settings.subtitle_size, 0.5..=2.0)
                    .custom_formatter(|size, _| format!("{:.0}%", size * 100.0)),
            );
            ui.end_row();
            ui.label("Colour");
            rgb_button(ui, &mut settings.subtitle_color, "Subtitle colour", palette);
            ui.end_row();
            ui.label("Outline");
            ui.horizontal(|ui| {
                let color = &mut settings.subtitle_outline_color;
                rgb_button(ui, color, "Outline colour", palette);
                ui.add(
                    egui::Slider::new(&mut settings.subtitle_outline, 0.0..=3.0)
                        .custom_formatter(|width, _| format!("{:.0}%", width * 100.0)),
                );
            });
            ui.end_row();
            ui.label("Background");
            ui.add(
                egui::Slider::new(&mut settings.subtitle_background, 0.0..=1.0)
                    .custom_formatter(|opacity, _| format!("{:.0}%", opacity * 100.0)),
            );
            ui.end_row();
        });
    // The preview: a line on a stand-in for a film frame, at the size it
    // would have on a picture shown 540 px tall.
    let width = ui.available_width().min(460.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 140.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let mut sky = Mesh::default();
    let (top, bottom) = (
        Color32::from_rgb(92, 128, 170),
        Color32::from_rgb(214, 186, 150),
    );
    sky.colored_vertex(rect.left_top(), top);
    sky.colored_vertex(rect.right_top(), top);
    sky.colored_vertex(rect.right_bottom(), bottom);
    sky.colored_vertex(rect.left_bottom(), bottom);
    sky.add_triangle(0, 1, 2);
    sky.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(sky));
    let size = (540.0 * 0.05 * settings.subtitle_size).max(12.0);
    let galley = subtitle_galley(
        &painter,
        "The quick brown fox jumps\nover the lazy dog",
        size,
        width * 0.85,
        settings,
        subtitles.family,
    );
    let placed = Rect::from_center_size(rect.center(), galley.size());
    paint_subtitle(&painter, placed, galley, size, settings);
    ui.label(
        egui::RichText::new(
            "Subtitles move into the black bars when they fit there. Font, colour, outline \
             and background apply to text subtitles (SubRip, ASS, WebVTT); picture \
             subtitles (Blu-ray, DVD) keep their own look and only change size.",
        )
        .color(palette.muted),
    );
}

/// A button showing the subtitle font that opens a searchable list of the
/// installed fonts. The preview below shows the font picked.
pub(super) fn font_picker(ui: &mut egui::Ui, font: &mut String, search: &mut String) {
    let label = if font.is_empty() {
        "Ommata's font"
    } else {
        font.as_str()
    };
    let button = hand(ui.button(label));
    egui::Popup::menu(&button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(260.0);
            ui.add(egui::TextEdit::singleline(search).hint_text("Search fonts"));
            let Some(installed) = fonts::installed(ui.ctx()) else {
                ui.label("Listing fonts…");
                return;
            };
            let query = search.to_lowercase();
            egui::ScrollArea::vertical()
                .max_height(280.0)
                .show(ui, |ui| {
                    if query.is_empty()
                        && hand(ui.selectable_label(font.is_empty(), "Ommata's font")).clicked()
                    {
                        font.clear();
                    }
                    for candidate in installed
                        .iter()
                        .filter(|candidate| candidate.family.to_lowercase().contains(&query))
                    {
                        let selected = *font == candidate.family;
                        if hand(ui.selectable_label(selected, &candidate.family)).clicked() {
                            *font = candidate.family.clone();
                        }
                    }
                });
        });
}

/// The memory key of the subtitles button's place, for the screenshot tool.
#[cfg(test)]
pub(super) const SUBTITLES_BUTTON: &str = "subtitles button";

/// The menu under the player's subtitles button: off or a track; how they
/// look is in Settings. Returns the track picked (`Some(None)` for off), if
/// any.
pub(super) fn subtitles_menu(
    button: &egui::Response,
    tracks: &[subtitle::Track],
    chosen: Option<usize>,
) -> Option<Option<usize>> {
    let mut picked = None;
    egui::Popup::menu(button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(220.0);
            ui.label(egui::RichText::new("Subtitles").strong());
            if hand(ui.selectable_label(chosen.is_none(), "Off")).clicked() {
                picked = Some(None);
            }
            for (index, track) in tracks.iter().enumerate() {
                let selected = chosen == Some(index);
                if hand(ui.selectable_label(selected, &track.label)).clicked() {
                    picked = Some(Some(index));
                }
            }
        });
    picked
}

/// The first key of each quick tag, or a dash when it has none.
pub(crate) fn quick_tag_keys(keymap: &Keymap) -> [String; 9] {
    std::array::from_fn(|index| {
        keymap
            .keys(Action::QuickTag(index as u8))
            .first()
            .map_or("–".to_string(), ToString::to_string)
    })
}
