//! What compare mode draws: the two panes and the bars over them.

use super::canvas::VideoPicture;
use super::compare::{Compare, Pane, PaneView, Videos};
use super::*;
use ommata_player::pair::{Pair, Side};
use ommata_player::sync::AutoSync;

/// Where tests find the offset's field.
#[cfg(test)]
pub(super) const OFFSET_FIELD: &str = "compare offset field";

/// The line between the two pictures.
const DIVIDER: f32 = 2.0;
/// The space from the window's edges to the bars.
const EDGE: f32 = 12.0;
/// Room left around the middle of the window's top for the compare bar.
const TOP_BAR_ROOM: f32 = 100.0;

/// `rect` in two equal parts: side by side, or one above the other in a
/// window taller than wide.
fn split(rect: Rect) -> [Rect; 2] {
    let half = DIVIDER / 2.0;
    let center = rect.center();
    if rect.width() >= rect.height() {
        [
            Rect::from_min_max(rect.min, pos2(center.x - half, rect.bottom())),
            Rect::from_min_max(pos2(center.x + half, rect.top()), rect.max),
        ]
    } else {
        [
            Rect::from_min_max(rect.min, pos2(rect.right(), center.y - half)),
            Rect::from_min_max(pos2(rect.left(), center.y + half), rect.max),
        ]
    }
}

/// The side `pointer` is over in a window of `rect`.
pub(super) fn side_at(rect: Rect, pointer: Pos2) -> Side {
    let [left, _] = split(rect);
    if left.contains(pointer) {
        Side::Left
    } else {
        Side::Right
    }
}

/// A picture ready to draw: its size, and its shape once placed.
struct Picture {
    size: Vec2,
    shape: Box<dyn FnOnce(Rect) -> Shape>,
}

/// The size to decode a video at to draw it whole in `rect`.
fn set_target(videos: &mut Videos, side: Side, picture: &VideoPicture, rect: Rect, scale: f32) {
    let target = picture.target(rect, scale);
    videos.pair.player(side).set_target(target.0, target.1);
    let old = videos.targets[side.index()].replace(target);
    if old.is_some_and(|old| old != target) {
        videos.resized_at = Some(Instant::now());
    }
}

/// Decode the paused frames again for a new size, once zooming settles.
fn refresh_resized(ctx: &egui::Context, videos: &mut Videos) {
    let Some(at) = videos.resized_at else {
        return;
    };
    let left = RESIZE_SETTLE.saturating_sub(at.elapsed());
    if videos.pair.paused() && !left.is_zero() {
        ctx.request_repaint_after(left);
        return;
    }
    videos.resized_at = None;
    if videos.pair.paused() {
        videos.pair.seek(videos.pair.time());
    }
}

/// Zoom and pan `view` as the pointer asks over its pane.
fn steer(ui: &egui::Ui, response: &egui::Response, view: PaneView, pane: &Pane) -> PaneView {
    let mut view = view;
    if response.double_clicked() {
        return PaneView::default();
    }
    let (scroll, pinch, pointer) = ui.input(|input| {
        (
            input.smooth_scroll_delta.y,
            input.zoom_delta(),
            input.pointer.hover_pos(),
        )
    });
    let factor = (scroll * 0.0025).exp() * pinch;
    if (factor - 1.0).abs() > 1e-4
        && response.contains_pointer()
        && let Some(pointer) = pointer
    {
        view = view.zoomed_at(pane, pointer, factor);
    }
    if view.overflows(pane) {
        if response.dragged() {
            view = view.panned(pane, response.drag_delta());
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
    }
    view
}

impl App {
    /// The two pictures side by side.
    pub(super) fn compare_canvas(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let palette = self.theme.palette;
        let Some(mut compare) = self.compare.take() else {
            return;
        };
        for (side, area) in Side::BOTH.into_iter().zip(split(rect)) {
            let id = Id::unique(("compare pane", side.index()));
            let response = ui.interact(area, id, Sense::click_and_drag());
            if response.clicked()
                && let Some(videos) = &mut compare.videos
            {
                videos.pair.toggle_play();
            }
            match self.pane_picture(&compare, side) {
                Ok(Some(picture)) => {
                    let pane = Pane {
                        rect: area,
                        picture: picture.size,
                    };
                    compare.panes[side.index()] = Some(pane);
                    let view = compare.views[side.index()];
                    let steered = steer(ui, &response, view, &pane);
                    if steered != view {
                        compare.set_view(side, steered);
                        // The left side is drawn already.
                        ui.ctx().request_repaint();
                    }
                    let place = steered.picture_rect(&pane);
                    let painter = ui.painter().with_clip_rect(area);
                    painter.add((picture.shape)(place));
                    self.after_video(ui, &mut compare, side, place);
                }
                Ok(None) => {}
                Err(message) => centered_text(ui, area, &message, palette.muted),
            }
        }
        if let Some(videos) = &mut compare.videos {
            refresh_resized(ui.ctx(), videos);
        }
        let [left, right] = split(rect);
        let divider = Rect::from_two_pos(
            pos2(
                right.left().min(left.right()),
                right.top().min(left.bottom()),
            ),
            pos2(
                right.left().max(left.right()),
                right.top().max(left.bottom()),
            ),
        );
        let color = lerp(palette.surface, palette.fg, 0.2);
        ui.painter().rect_filled(divider, 0.0, color);
        self.compare = Some(compare);
    }

    /// What `side` shows: a picture, nothing yet, or why there is none.
    fn pane_picture(&self, compare: &Compare, side: Side) -> Result<Option<Picture>, String> {
        let path = &compare.paths[side.index()];
        let Some(videos) = &compare.videos else {
            return match self.images.get(path) {
                Some(Slot::Ready { texture, size }) => {
                    let edit = self.edits.get(path).copied().unwrap_or_default();
                    let [width, height] = edit.output_size(*size);
                    let texture = texture.id();
                    Ok(Some(Picture {
                        size: vec2(width as f32, height as f32),
                        shape: Box::new(move |rect| edited_image(texture, rect, &edit)),
                    }))
                }
                Some(Slot::Failed(error)) => Err(format!("Can't open this image\n{error}")),
                _ => Ok(None),
            };
        };
        let player = videos.pair.player(side);
        if let Some(error) = &player.error {
            return Err(format!("Can't play this file\n{error}"));
        }
        if player.info.is_some() && !player.has_video() {
            return Err("This file has no video".into());
        }
        let texture = videos.screens[side.index()]
            .texture()
            .filter(|_| player.has_frame());
        let picture = VideoPicture::of(player, self.turns_of(path));
        Ok(texture.zip(picture).map(|(texture, picture)| Picture {
            size: picture.size,
            shape: Box::new(move |rect| picture.shape(texture, rect)),
        }))
    }

    /// Have the video drawn in `place` decode at that size, and say when it
    /// waits for the network.
    fn after_video(&self, ui: &egui::Ui, compare: &mut Compare, side: Side, place: Rect) {
        let turns = self.turns_of(&compare.paths[side.index()]);
        let pane = compare.panes[side.index()];
        let Some(videos) = &mut compare.videos else {
            return;
        };
        let player = videos.pair.player(side);
        if let (Some(done), Some(pane)) = (player.buffering(), pane) {
            buffering_pill(ui, pane.rect.center(), done, &self.theme.palette);
        }
        if let Some(picture) = VideoPicture::of(player, turns) {
            let scale = ui.ctx().pixels_per_point();
            set_target(videos, side, &picture, place, scale);
        }
    }

    /// The bars over a comparison: each file's name, the view's buttons, and
    /// the player of two videos.
    pub(super) fn compare_bars(&mut self, ctx: &egui::Context, opacity: f32) {
        let Some(mut compare) = self.compare.take() else {
            return;
        };
        let palette = self.theme.palette;
        let window = ctx.content_rect();
        let areas = split(window);
        for (side, area) in Side::BOTH.into_iter().zip(areas) {
            self.pane_name(ctx, &mut compare, side, area, opacity);
        }
        let mut leave = false;
        egui::Area::new(Id::unique("compare top"))
            .anchor(Align2::CENTER_TOP, vec2(0.0, EDGE))
            .show(ctx, |ui| {
                ui.set_opacity(opacity);
                bar_frame(&palette).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let tip = "Zoom and move both together";
                        if icon_toggle(ui, Icon::Link, compare.linked, tip).clicked() {
                            compare.toggle_linked();
                        }
                        let tip = self.tip("Fullscreen", Action::Fullscreen);
                        if icon(ui, Icon::Fullscreen, &tip).clicked() {
                            toggle_fullscreen(ctx);
                        }
                        let tip = self.tip("Stop comparing", Action::Compare);
                        leave = icon(ui, Icon::Close, &tip).clicked();
                    });
                });
            });
        let use_gpu = self.use_gpu();
        let paths = compare.paths.clone();
        if let Some(videos) = compare
            .videos
            .as_mut()
            .filter(|videos| videos.pair.is_open())
        {
            let mute_tip = self.tip("Mute", Action::Mute);
            let width = (window.width() - 32.0).min(900.0) - 24.0;
            egui::Area::new(Id::unique("compare bottom"))
                .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -EDGE))
                .show(ctx, |ui| {
                    ui.set_opacity(opacity);
                    bar_frame(&palette).show(ui, |ui| {
                        ui.set_width(width);
                        self.player_row(ui, &mut videos.pair, width, &mute_tip);
                        ui.horizontal(|ui| {
                            self.offset_controls(ui, &mut videos.pair);
                            ui.separator();
                            sync_button(ui, videos, &paths, use_gpu);
                        });
                    });
                });
        }
        self.compare = Some(compare);
        if leave {
            self.toggle_compare(ctx);
        }
    }

    /// A card in the corner after another file was opened, offering to compare
    /// it with the one open before.
    pub(super) fn compare_card(&mut self, ctx: &egui::Context) {
        if self.compare.is_some() || self.page.is_some() {
            return;
        }
        let Some(before) = self.compare_offer.clone() else {
            return;
        };
        let palette = self.theme.palette;
        let offset = if self.player.is_some() { -84.0 } else { -24.0 };
        let name = before.file_name().unwrap_or_default().to_string_lossy();
        egui::Area::new(Id::unique("compare card"))
            .anchor(Align2::LEFT_BOTTOM, vec2(16.0, offset))
            .show(ctx, |ui| {
                bar_frame(&palette).show(ui, |ui| {
                    ui.add_space(4.0);
                    let title = "Compare with the open file?";
                    ui.label(egui::RichText::new(title).strong());
                    let about = format!("{} was open before.", ellipsize(&name, 32));
                    let about = egui::RichText::new(about).color(palette.muted);
                    ui.add(egui::Label::new(about).extend());
                    ui.horizontal(|ui| {
                        if filled_button(ui, "Compare", palette.accent, &palette).clicked() {
                            self.start_compare(ctx, &before);
                        }
                        if hand(ui.button("Not now")).clicked() {
                            self.compare_offer = None;
                        }
                    });
                    ui.horizontal(|ui| {
                        if hand(ui.button("Not until restart")).clicked() {
                            self.compare_offer = None;
                            self.compare_offer_off = true;
                        }
                        let never = hand(ui.button("Never ask"));
                        if never
                            .on_hover_text("Settings can turn it on again")
                            .clicked()
                        {
                            self.compare_offer = None;
                            self.settings.compare_offer = false;
                            if let Err(error) = self.settings.save() {
                                self.notify(ctx, format!("Couldn't save settings: {error}"));
                            }
                        }
                    });
                    ui.add_space(2.0);
                });
            });
    }

    /// The name of `side`'s file in the outer corner of its pane, with the
    /// button that lets its sound play.
    fn pane_name(
        &self,
        ctx: &egui::Context,
        compare: &mut Compare,
        side: Side,
        area: Rect,
        opacity: f32,
    ) {
        let path = &compare.paths[side.index()];
        let beside = area.width() < ctx.content_rect().width();
        let (corner, pivot) = if beside && side == Side::Right {
            (area.right_top() + vec2(-EDGE, EDGE), Align2::RIGHT_TOP)
        } else {
            (area.left_top() + vec2(EDGE, EDGE), Align2::LEFT_TOP)
        };
        let room = ctx.content_rect().width() / 2.0 - TOP_BAR_ROOM - EDGE - 2.0 * BAR_MARGIN;
        egui::Area::new(Id::unique(("compare name", side.index())))
            .fixed_pos(corner)
            .pivot(pivot)
            .show(ctx, |ui| {
                ui.set_opacity(opacity);
                bar_frame(&self.theme.palette).show(ui, |ui| {
                    ui.set_max_width(room.max(60.0));
                    ui.horizontal(|ui| {
                        if let Some(videos) = &mut compare.videos {
                            let heard = videos.pair.heard() == side;
                            let speaker = if heard { Icon::Volume } else { Icon::Muted };
                            let tip = "Play the sound of this video";
                            if icon_toggle(ui, speaker, heard, tip).clicked() {
                                videos.pair.hear(side);
                            }
                        }
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        ui.add(egui::Label::new(name).truncate())
                            .on_hover_text(path.to_string_lossy());
                    });
                });
            });
    }

    /// Play, the time, the seek bar over both videos, and the volume.
    fn player_row(&mut self, ui: &mut egui::Ui, pair: &mut Pair, width: f32, mute_tip: &str) {
        let palette = self.theme.palette;
        let (start, end) = pair.span();
        let duration = end - start;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = BAR_GAP;
            let play = if pair.paused() {
                Icon::Play
            } else {
                Icon::Pause
            };
            if icon(ui, play, "Play/pause (Space)").clicked() {
                pair.toggle_play();
            }
            let position = pair.time() - start;
            let text = format!("{} / {}", fmt_time(position), fmt_time(duration));
            ui.label(egui::RichText::new(text).monospace().size(12.0));
            let used = ui.min_rect().width() + VOLUME_WIDTH + ICON_SIZE + 3.0 * BAR_GAP;
            let (action, _) = timeline(
                ui,
                width - used,
                position,
                duration,
                None,
                None,
                &mut self.drag,
                &palette,
            );
            match action {
                Some(BarAction::Scrub(time)) => {
                    self.resume_after_drag.get_or_insert(!pair.paused());
                    pair.scrub(time + start);
                }
                Some(BarAction::Seek(time, _)) => {
                    pair.seek(time + start);
                    self.end_compare_drag(pair);
                }
                _ => {}
            }
            let volume_icon = if pair.muted || pair.volume == 0.0 {
                Icon::Muted
            } else {
                Icon::Volume
            };
            if icon(ui, volume_icon, mute_tip).clicked() {
                pair.muted = !pair.muted;
            }
            let muted = pair.muted;
            if volume_bar(ui, VOLUME_WIDTH, &mut pair.volume, muted, &palette) {
                pair.muted = false;
            }
        });
    }

    /// Shift the right video against the left one.
    fn offset_controls(&mut self, ui: &mut egui::Ui, pair: &mut Pair) {
        let frame = pair.frame_secs(Side::Right);
        let furthest = -pair.player(Side::Right).duration()..=pair.player(Side::Left).duration();
        ui.label("Right video starts")
            .on_hover_text("How much later the right video starts than the left one");
        let earlier = ui.button("−").on_hover_text("One frame earlier");
        if earlier.clicked() {
            pair.set_offset(pair.offset() - frame);
        }
        let mut offset = pair.offset();
        let field = ui
            .add(
                egui::DragValue::new(&mut offset)
                    .speed(0.02)
                    .range(furthest)
                    .custom_formatter(|value, _| format!("{value:+.3}"))
                    .suffix(" s")
                    .update_while_editing(false),
            )
            .on_hover_text("Drag, or click to type seconds");
        // Where the smoke test drags.
        #[cfg(test)]
        ui.ctx().data_mut(|data| {
            data.insert_temp(Id::unique(OFFSET_FIELD), field.rect);
        });
        if field.dragged() {
            if field.changed() {
                self.resume_after_drag.get_or_insert(!pair.paused());
                pair.drag_offset(offset);
            }
        } else if field.drag_stopped() {
            pair.set_offset(offset);
            self.end_compare_drag(pair);
        } else if field.changed() {
            pair.set_offset(offset);
        }
        if ui.button("+").on_hover_text("One frame later").clicked() {
            pair.set_offset(pair.offset() + frame);
        }
        let reset = ui.add_enabled(pair.offset() != 0.0, egui::Button::new("Reset"));
        if reset
            .on_hover_text("Both start at their own beginning")
            .clicked()
        {
            pair.set_offset(0.0);
        }
    }

    /// Play on after a drag that interrupted playing.
    fn end_compare_drag(&mut self, pair: &mut Pair) {
        if self.resume_after_drag.take() == Some(true) {
            pair.set_paused(false);
        }
    }
}

/// Start the search for the offset, or stop the one that runs.
fn sync_button(ui: &mut egui::Ui, videos: &mut Videos, paths: &[PathBuf; 2], use_gpu: bool) {
    if videos.sync.is_some() {
        ui.spinner();
        if ui.button("Stop syncing").clicked() {
            videos.sync = None;
        }
        return;
    }
    let button = ui
        .button("Auto sync")
        .on_hover_text("Line the videos up by their sound, or by their picture");
    if button.clicked() {
        let [left, right] = paths.clone();
        let waker = screen::waker(ui.ctx());
        videos.sync = Some(AutoSync::spawn(left, right, waker, use_gpu));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_picks_the_side_it_is_over() {
        let wide = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 600.0));
        assert_eq!(side_at(wide, pos2(10.0, 590.0)), Side::Left);
        assert_eq!(side_at(wide, pos2(900.0, 10.0)), Side::Right);
        let tall = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 1000.0));
        assert_eq!(side_at(tall, pos2(590.0, 10.0)), Side::Left);
        assert_eq!(side_at(tall, pos2(10.0, 900.0)), Side::Right);
    }

    #[test]
    fn the_panes_are_equal_and_follow_the_windows_shape() {
        let wide = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 600.0));
        let [left, right] = split(wide);
        assert_eq!(left.size(), vec2(499.0, 600.0));
        assert_eq!(left.size(), right.size());
        assert!(left.right() < right.left());

        let tall = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 1000.0));
        let [top, bottom] = split(tall);
        assert_eq!(top.size(), vec2(600.0, 499.0));
        assert_eq!(top.size(), bottom.size());
        assert!(top.bottom() < bottom.top());
    }
}
