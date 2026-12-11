//! The key bindings pages.

use super::*;

/// One row of Help's key search: the keys, what they do, their group, and
/// the colour dot of a label action.
pub(super) struct KeyRow {
    pub(super) keys: String,
    pub(super) label: String,
    pub(super) group: &'static str,
    pub(super) dot: Option<Color32>,
}

/// Help's key search: every shortcut on a row of its own, filtered and
/// ranked by a fuzzy match of `query` against the keys, the action and its
/// group. Quick tags are listed by their tag, and only when set.
pub(super) fn keys_overview(
    ui: &mut egui::Ui,
    settings: &Settings,
    query: &mut String,
    room: f32,
    palette: &ommata_ui::theme::Palette,
) {
    let keymap = &settings.keys;
    let mut rows = Vec::new();
    for group in keys::GROUPS {
        for action in Action::all().into_iter().filter(|a| a.group() == group) {
            let keys = keymap.keys(action);
            if keys.is_empty() {
                continue;
            }
            let label = match action {
                Action::QuickTag(index) => {
                    let tag = tags::normalize(&settings.quick_tags[usize::from(index)]);
                    if tag.is_empty() {
                        continue;
                    }
                    format!("Quick tag: {tag}")
                }
                _ => action.label(),
            };
            let dot = match action {
                Action::Label(index) => tags::LABELS.get(usize::from(index)).map(|(_, c)| *c),
                _ => None,
            };
            let keys = keys.iter().map(ToString::to_string).collect::<Vec<_>>();
            rows.push(KeyRow {
                keys: keys.join(", "),
                label,
                group,
                dot,
            });
        }
        // Keys that work only in a mode, and can't be changed.
        let fixed: &[(&str, &str)] = match group {
            "Video" => &[("Esc", "Leave trim")],
            "Tags" => &[("Esc", "Close the tag bar")],
            "Photo" => &[("Enter", "Apply crop"), ("Esc", "Leave crop")],
            "View" => &[("Esc", "Leave fullscreen")],
            _ => &[],
        };
        rows.extend(fixed.iter().map(|(keys, label)| KeyRow {
            keys: keys.to_string(),
            label: label.to_string(),
            group,
            dot: None,
        }));
        if group == "Photo" {
            rows.extend(ASPECTS.iter().enumerate().map(|(index, (name, _))| KeyRow {
                keys: (index + 1).to_string(),
                label: format!("Crop shape {name}, while cropping"),
                group,
                dot: None,
            }));
        }
    }
    let search = ui.add(
        egui::TextEdit::singleline(query)
            .hint_text("Search keys")
            .desired_width(f32::INFINITY),
    );
    // Typing on the open page searches straight away.
    if ui.memory(|memory| memory.focused().is_none()) {
        search.request_focus();
    }
    let mut shown: Vec<(i32, &KeyRow)> = rows
        .iter()
        .filter_map(|row| {
            let text = format!("{} {} {}", row.label, row.keys, row.group);
            fuzzy_score(query, &text).map(|score| (score, row))
        })
        .collect();
    // Best match first; ties keep the groups' order.
    shown.sort_by_key(|(score, _)| -score);
    ui.add_space(4.0);
    egui::ScrollArea::vertical()
        .id_salt("key search")
        .max_height(room)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            if shown.is_empty() {
                ui.label(egui::RichText::new("No keys match.").color(palette.muted));
            }
            egui::Grid::new("key search rows")
                .num_columns(3)
                .spacing([14.0, 4.0])
                .striped(false)
                .show(ui, |ui| {
                    for (_, row) in &shown {
                        ui.label(
                            egui::RichText::new(&row.keys)
                                .monospace()
                                .size(11.5)
                                .color(palette.accent),
                        );
                        ui.horizontal(|ui| {
                            if let Some(color) = row.dot {
                                let (dot, _) =
                                    ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                                ui.painter().circle_filled(dot.center(), 5.0, color);
                            }
                            ui.label(egui::RichText::new(&row.label).size(12.5));
                        });
                        ui.label(
                            egui::RichText::new(row.group)
                                .size(11.5)
                                .color(palette.muted),
                        );
                        ui.end_row();
                    }
                });
        });
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new("Change keys and quick tags in Settings.")
            .color(palette.muted)
            .size(12.0),
    );
}

/// How well `query` fuzzily matches `text`, or `None` when it doesn't: each
/// word of the query must appear in order, letters may be skipped. Runs of
/// letters and matches at the start of a word score higher. Case is ignored.
pub(super) fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let mut total = 0;
    // Where the previous query word's match ended, to reward words that
    // follow on in the text ("ctrl f" finds "Ctrl+F" first).
    let mut previous_end: Option<usize> = None;
    for word in query.to_lowercase().split_whitespace() {
        let word: Vec<char> = word.chars().collect();
        let mut best: Option<(i32, usize)> = None;
        // Try each place the word's first letter appears, keep the best.
        for start in (0..text.len()).filter(|&i| text[i] == word[0]) {
            let mut score = 0;
            let mut at = start;
            let mut last: Option<usize> = None;
            let mut matched = true;
            for &letter in &word {
                let Some(found) = (at..text.len()).find(|&i| text[i] == letter) else {
                    matched = false;
                    break;
                };
                score += 1;
                match last {
                    Some(p) if p + 1 == found => score += 5,
                    Some(p) => score -= (found - p - 1).min(5) as i32,
                    None => {}
                }
                if found == 0 || !text[found - 1].is_alphanumeric() {
                    score += 8;
                }
                last = Some(found);
                at = found + 1;
            }
            if !matched {
                continue;
            }
            // A whole word, not the start of a longer one.
            if text.get(at).is_none_or(|c| !c.is_alphanumeric()) {
                score += 3;
            }
            if previous_end.is_some_and(|end| start == end + 1) {
                score += 10;
            }
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, at));
            }
        }
        let (score, end) = best?;
        total += score;
        previous_end = Some(end);
    }
    Some(total)
}

/// Every keyboard shortcut, grouped. Clicking a key waits for the new one
/// (`rebinding`); right-clicking takes it away; + adds another key.
/// The keybind list's height: twice the category tabs beside it. Longer
/// categories (Tags) scroll within it, so the page stays small.
pub(super) fn keybinds_list_height(ui: &egui::Ui) -> f32 {
    let tabs = keys::GROUPS
        .iter()
        .filter(|group| **group != "Save")
        .count() as f32;
    let tab_pane = tabs * KEYBIND_TAB_HEIGHT + (tabs - 1.0) * ui.spacing().item_spacing.y + 8.0;
    2.0 * tab_pane
}

/// Height of a category tab on the Keybinds page.
pub(super) const KEYBIND_TAB_HEIGHT: f32 = 26.0;

pub(super) fn keybinds_ui(
    ui: &mut egui::Ui,
    keymap: &mut Keymap,
    rebinding: &mut Option<Rebind>,
    quick_tags: &[String; 9],
    palette: &ommata_ui::theme::Palette,
) {
    ui.label(
        egui::RichText::new("Click a key to change it, right-click to remove it.")
            .color(palette.muted)
            .size(12.0),
    );
    // The category picked on the left, kept while Settings is open.
    let id = Id::unique("keybind group");
    let height = keybinds_list_height(ui);
    let mut picked: &str = ui
        .data(|data| data.get_temp(id))
        .filter(|group| *group != "Save")
        .unwrap_or(keys::GROUPS[0]);
    ui.horizontal_top(|ui| {
        // The tab pane on its own background, set apart from the keys.
        egui::Frame::new()
            .fill(palette.surface)
            .corner_radius(6.0)
            .inner_margin(4.0)
            .show(ui, |ui| {
                ui.set_width(90.0);
                ui.set_min_height(height - 8.0);
                ui.vertical(|ui| {
                    // Fixed keys (saving, quitting, Esc) are listed in Help.
                    let editable = keys::GROUPS.into_iter().filter(|group| *group != "Save");
                    for group in editable {
                        let tab = egui::Button::selectable(picked == group, group)
                            .min_size(vec2(90.0, KEYBIND_TAB_HEIGHT));
                        if hand(ui.add(tab)).clicked() {
                            picked = group;
                        }
                    }
                });
            });
        // A separator would take the modal's whole height, which is last
        // frame's size plus spacing, and the window would grow every frame.
        let (line, _) = ui.allocate_exact_size(vec2(17.0, height), Sense::hover());
        let stroke = Stroke::new(1.0, palette.muted.gamma_multiply(0.5));
        ui.painter().vline(line.center().x, line.y_range(), stroke);
        // A fixed height, so the page keeps its size between categories;
        // the list scrolls within it.
        egui::ScrollArea::vertical()
            .id_salt("keybind list")
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([true, false])
            // The row lays out sideways; the list inside runs down.
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    egui::Grid::new(picked)
                        .num_columns(2)
                        .spacing([10.0, 3.0])
                        .min_col_width(150.0)
                        .show(ui, |ui| {
                            for action in Action::all().into_iter().filter(|a| a.group() == picked)
                            {
                                let label = match action {
                                    Action::QuickTag(index) => {
                                        let tag = tags::normalize(&quick_tags[usize::from(index)]);
                                        if tag.is_empty() {
                                            format!("Quick tag {} (not set)", index + 1)
                                        } else {
                                            format!("Tag {tag} on / off")
                                        }
                                    }
                                    _ => action.label(),
                                };
                                ui.label(egui::RichText::new(label).size(12.5));
                                ui.horizontal(|ui| {
                                    keybind_buttons(ui, keymap, rebinding, action, palette);
                                });
                                ui.end_row();
                            }
                        });
                })
            });
    });
    ui.data_mut(|data| data.insert_temp(id, picked));
    ui.add_space(6.0);
    if ui
        .add_enabled(
            !keymap.is_default(),
            egui::Button::new("Restore default keys"),
        )
        .clicked()
    {
        *keymap = Keymap::default();
        *rebinding = None;
    }
}

/// Take the next key press out of this frame's input, so nothing else
/// (like Esc closing the window it's typed in) reacts to it.
pub(super) fn take_key_press(ctx: &egui::Context) -> Option<(Key, egui::Modifiers)> {
    ctx.input_mut(|input| {
        let index = input
            .events
            .iter()
            .position(|event| matches!(event, egui::Event::Key { pressed: true, .. }))?;
        match input.events.remove(index) {
            egui::Event::Key { key, modifiers, .. } => Some((key, modifiers)),
            _ => None,
        }
    })
}

/// The keys of `action` as buttons, and + to add one.
pub(super) fn keybind_buttons(
    ui: &mut egui::Ui,
    keymap: &mut Keymap,
    rebinding: &mut Option<Rebind>,
    action: Action,
    palette: &ommata_ui::theme::Palette,
) {
    let keys = keymap.keys(action);
    let current = *rebinding;
    let waiting = |slot: Option<usize>| current == Some(Rebind { action, slot });
    for (index, chord) in keys.iter().enumerate() {
        let text = if waiting(Some(index)) {
            egui::RichText::new("Press a key…").color(palette.fg)
        } else {
            egui::RichText::new(chord.to_string())
                .monospace()
                .color(palette.accent)
        };
        let button = hand(ui.button(text)).on_hover_text("Click to change, right-click to remove");
        if button.clicked() {
            *rebinding = Some(Rebind {
                action,
                slot: Some(index),
            });
        }
        if button.secondary_clicked() {
            let mut kept = keys.clone();
            kept.remove(index);
            keymap.set(action, kept);
            *rebinding = None;
        }
    }
    let add = if waiting(None) { "Press a key…" } else { "+" };
    if hand(ui.button(add)).on_hover_text("Add a key").clicked() {
        *rebinding = Some(Rebind { action, slot: None });
    }
}

/// A quiet button at `rect`: an icon and a label, muted until hovered.
pub(super) fn icon_label_button(
    ui: &mut egui::Ui,
    rect: Rect,
    icon: Icon,
    label: &str,
    palette: &ommata_ui::theme::Palette,
) -> egui::Response {
    let response = ui.interact(rect, Id::unique(("icon-label", label)), Sense::click());
    let color = if response.hovered() {
        let fill = ui.visuals().widgets.hovered.weak_bg_fill;
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
        palette.fg
    } else {
        palette.muted
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(14.0), color);
    let width = 16.0 + 8.0 + galley.size().x;
    let left = rect.center().x - width / 2.0;
    paint_icon(ui.painter(), icon, pos2(left + 8.0, rect.center().y), color);
    let text_pos = pos2(left + 24.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, color);
    focus_ring(ui, &response);
    hand(response)
}
