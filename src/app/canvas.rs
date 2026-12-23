//! The image and video area.

use super::*;

impl App {
    pub(super) fn canvas(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let palette = self.theme.palette;
        let response = ui.interact(rect, Id::unique("canvas"), Sense::click_and_drag());
        // Double-click fits the picture to the window again after zooming.
        if response.double_clicked() && self.crop.is_none() && !self.annotating() {
            self.zoom = None;
            self.pan = Vec2::ZERO;
        }
        let Some(path) = self.current().cloned() else {
            self.empty_state(ui, rect);
            return;
        };
        match library::kind(&path) {
            Some(Kind::Image) => self.image_canvas(ui, rect, &response, &path),
            Some(Kind::Video | Kind::Audio) => {
                let Some((_, player)) = &self.player else {
                    // Not opened yet (skipping past).
                    self.video_stand_in(ui, rect, &response, &path);
                    return;
                };
                if let Some(error) = &player.error {
                    centered_text(
                        ui,
                        rect,
                        &format!("Can't play this file\n{error}"),
                        palette.muted,
                    );
                    self.held = None;
                    return;
                }
                if player.info.is_some() && !player.has_video() {
                    self.held = None;
                    // Audio alone: an empty screen that still plays and pauses.
                    if response.clicked() {
                        self.toggle_play();
                    }
                    return;
                }
                let (Some(texture), Some(info)) = (
                    self.view.texture().filter(|_| player.has_frame()),
                    &player.info,
                ) else {
                    // Not started yet: its first frame if decoded ahead,
                    // else the frame of the video just left.
                    self.video_stand_in(ui, rect, &response, &path);
                    return;
                };
                // The file's own turn (phone video) and the user's.
                let turns = (info.turns + self.turns_of(&path)) % 4;
                let video_size = vec2(info.size[0] as f32, info.size[1] as f32);
                // Black bars baked into the frame are cropped away, so the
                // window shows around the picture as around any other.
                // Unturned only: the bars are rows and columns of the decoded
                // frame.
                let area = player
                    .picture_area()
                    .filter(|_| turns == 0)
                    .unwrap_or(PictureArea::FULL);
                let mut size = vec2(
                    video_size.x * (area.right - area.left),
                    video_size.y * (area.bottom - area.top),
                );
                if turns % 2 == 1 {
                    size = vec2(size.y, size.x);
                }
                let shown_rect = self.zoom_view(ui, rect, rect, &response, size, f32::INFINITY);
                // The whole frame, bars included, reaching past the picture.
                let full_size = vec2(
                    shown_rect.width() / (area.right - area.left),
                    shown_rect.height() / (area.bottom - area.top),
                );
                let frame_rect = Rect::from_min_size(
                    pos2(
                        shown_rect.left() - area.left * full_size.x,
                        shown_rect.top() - area.top * full_size.y,
                    ),
                    full_size,
                );
                // Decode at the size shown, zoomed in or not; the decoder
                // never goes past the video's own resolution. It decodes
                // before turning, so a quarter turn swaps the sides.
                let scale = ui.ctx().pixels_per_point();
                let mut target = (
                    (frame_rect.width() * scale) as u32,
                    (frame_rect.height() * scale) as u32,
                );
                if turns % 2 == 1 {
                    target = (target.1, target.0);
                }
                if let Some((_, player)) = &mut self.player {
                    player.set_target(target.0, target.1);
                    // A paused frame was decoded for the old size: decode it
                    // again once the zoom settles, so zooming in shows detail.
                    if player.paused && self.video_target.is_some_and(|old| old != target) {
                        self.resized_at = Some(Instant::now());
                    }
                    if let Some(at) = self.resized_at {
                        let settle = Duration::from_millis(250);
                        if !player.paused {
                            self.resized_at = None;
                        } else if at.elapsed() >= settle {
                            self.resized_at = None;
                            let position = player.position;
                            player.seek(position, true);
                        } else {
                            ui.ctx().request_repaint_after(settle - at.elapsed());
                        }
                    }
                }
                self.video_target = Some(target);
                let shape = turned_image(texture, frame_rect, turns);
                let shape = if area == PictureArea::FULL {
                    shape
                } else {
                    cropped(texture, shown_rect, area)
                };
                ui.painter().add(shape.clone());
                self.drew(&path, shape, None);
                if turns == 0 {
                    self.draw_subtitles(ui, rect, frame_rect, video_size);
                }
                // A network file catching up: say so over the held frame.
                if let Some(done) = self
                    .player
                    .as_ref()
                    .and_then(|(_, player)| player.buffering())
                {
                    let text = format!("Buffering… {:.0}%", done * 100.0);
                    let painter = ui.painter();
                    let galley =
                        painter.layout_no_wrap(text, FontId::proportional(15.0), palette.fg);
                    let pill =
                        Rect::from_center_size(rect.center(), galley.size() + vec2(28.0, 14.0));
                    painter.rect_filled(
                        pill,
                        CornerRadius::same(14),
                        palette.surface.gamma_multiply(0.9),
                    );
                    painter.galley(pill.center() - galley.size() / 2.0, galley, palette.fg);
                }
                if response.clicked() {
                    self.toggle_play();
                }
            }
            None => {}
        }
    }

    /// Draw the subtitles due at the frame on screen over `frame`, the
    /// picture's rect inside the canvas `area`. A line that fits in the empty
    /// space below the picture (above, for a line at the top) moves there,
    /// off the film; one that doesn't stays on it.
    pub(super) fn draw_subtitles(
        &mut self,
        ui: &egui::Ui,
        area: Rect,
        frame: Rect,
        video_size: Vec2,
    ) {
        let Some((_, player)) = &self.player else {
            return;
        };
        let cues = player.subtitles().due(player.shown_time());
        // The film itself: the frame without bars baked into it.
        let film = player.picture_area().map_or(frame, |area| {
            let x = |fraction: f32| frame.left() + fraction * frame.width();
            let y = |fraction: f32| frame.top() + fraction * frame.height();
            Rect::from_x_y_ranges(x(area.left)..=x(area.right), y(area.top)..=y(area.bottom))
        });
        // Textures live only while their cue shows.
        self.subtitle_textures
            .retain(|(id, _), _| cues.iter().any(|cue| cue.id == *id));
        if cues.is_empty() {
            return;
        }
        let margin = (film.height() * 0.03).clamp(6.0, 24.0);
        // Above the bars while they show (last frame's, as the canvas is
        // drawn first).
        let area = Rect::from_x_y_ranges(
            area.x_range(),
            area.top()
                ..=self
                    .bottom_bar_top
                    .map_or(area.bottom(), |top| top.min(area.bottom())),
        );
        let below = Rect::from_x_y_ranges(film.x_range(), film.bottom()..=area.bottom());
        let above = Rect::from_x_y_ranges(film.x_range(), area.top()..=film.top());
        let settings = &self.settings;
        // Where a block of `size`, naturally at `natural`, goes.
        let place = |natural: Rect| -> Rect {
            let lower = natural.center().y > film.center().y;
            let space = if lower { below } else { above };
            // Inside a bar a line needs only a little air above and below.
            let fits = space.height() >= natural.height() + 2.0 * BAR_PADDING;
            let moved = fits;
            let mut placed = if moved {
                natural.translate(vec2(0.0, space.center().y - natural.center().y))
            } else {
                natural
            };
            // Never off the window.
            if placed.bottom() > area.bottom() - margin {
                placed = placed.translate(vec2(0.0, area.bottom() - margin - placed.bottom()));
            }
            if placed.top() < area.top() + margin {
                placed = placed.translate(vec2(0.0, area.top() + margin - placed.top()));
            }
            placed
        };
        let painter = ui.painter();
        let mut lines = Vec::new();
        for cue in &cues {
            // Picture cues: their canvas, scaled to cover the video and
            // centred on it (a 1080p track on 4K video, or on a cropped
            // encode), then to the screen.
            let [canvas_w, canvas_h] = cue.canvas;
            let to_video = (video_size.x / canvas_w.max(1.0)).max(video_size.y / canvas_h.max(1.0));
            let offset = (video_size - vec2(canvas_w, canvas_h) * to_video) / 2.0;
            let to_screen = frame.width() / video_size.x.max(1.0);
            let mut parts = Vec::new();
            for (index, part) in cue.parts.iter().enumerate() {
                match part {
                    ommata_player::subtitle::Part::Bitmap { image, rect } => {
                        let min = frame.min + (offset + rect.min.to_vec2() * to_video) * to_screen;
                        let shown = Rect::from_min_size(min, rect.size() * to_video * to_screen);
                        parts.push((index, image, shown));
                    }
                    ommata_player::subtitle::Part::Text(text) => lines.push(text.as_str()),
                }
            }
            let Some(union) = parts
                .iter()
                .map(|(_, _, rect)| *rect)
                .reduce(|a, b| a.union(b))
            else {
                continue;
            };
            // Resize about the block's centre, then place it.
            let scale = settings.subtitle_size;
            let sized = Rect::from_center_size(union.center(), union.size() * scale);
            let placed = place(sized);
            for (index, image, shown) in parts {
                let texture = self
                    .subtitle_textures
                    .entry((cue.id, index))
                    .or_insert_with(|| {
                        ui.ctx().load_texture(
                            "subtitle",
                            screen::color_image((**image).clone()),
                            TextureOptions::LINEAR,
                        )
                    });
                let rect = Rect::from_min_size(
                    placed.min + (shown.min - union.min) * scale,
                    shown.size() * scale,
                );
                painter.image(
                    texture.id(),
                    rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
        }
        if lines.is_empty() {
            return;
        }
        // Text cues: one centred block, styled.
        let size = (film.height() * 0.05 * settings.subtitle_size).max(12.0);
        let family = self.subtitle_font.family(&settings.subtitle_font);
        let galley = subtitle_galley(
            painter,
            &lines.join("\n"),
            size,
            frame.width() * 0.85,
            settings,
            family,
        );
        let natural = Rect::from_center_size(
            pos2(
                film.center().x,
                film.bottom() - film.height() * 0.06 - galley.size().y / 2.0,
            ),
            galley.size(),
        );
        paint_subtitle(painter, place(natural), galley, size, settings);
    }

    /// Note what the canvas drew for `path`: the file left before it needs
    /// holding on screen no longer.
    pub(super) fn drew(&mut self, path: &Path, shape: Shape, image: Option<TextureHandle>) {
        self.held = None;
        self.drawn = Some(Drawn {
            path: path.to_path_buf(),
            shape,
            _image: image,
            player: None,
        });
    }

    /// The first key of `action`, as shown in tips.
    pub(super) fn key_name(&self, action: Action) -> Option<String> {
        self.settings
            .keys
            .keys(action)
            .first()
            .map(ToString::to_string)
    }

    /// `text` with the first key of `action` after it, for a tooltip.
    pub(super) fn tip(&self, text: &str, action: Action) -> String {
        match self.key_name(action) {
            Some(key) => format!("{text} ({key})"),
            None => text.to_string(),
        }
    }

    /// Previous and next buttons on the left and right edges, halfway down.
    /// Each shows only while the pointer is over it, on a dark backing so it
    /// reads on any picture.
    pub(super) fn nav_arrows(&mut self, ui: &mut egui::Ui, rect: Rect) {
        if self.folder.files.len() < 2
            || self.crop.is_some()
            || self.page.is_some()
            || self.slideshow.on
        {
            return;
        }
        let ctx = ui.ctx().clone();
        for (delta, side) in [(-1, rect.left()), (1, rect.right())] {
            let zone = Rect::from_center_size(
                pos2(side - delta as f32 * NAV_ZONE.x / 2.0, rect.center().y),
                NAV_ZONE,
            );
            let response = ui
                .interact(zone, Id::unique(("nav arrow", delta)), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let shown = ctx.animate_bool_with_time(response.id, response.hovered(), 0.15);
            if shown > 0.0 {
                let backing = Rect::from_center_size(zone.center(), vec2(44.0, 88.0));
                let alpha = |full: f32| (full * shown) as u8;
                ui.painter()
                    .rect_filled(backing, 22.0, Color32::from_black_alpha(alpha(150.0)));
                // A chevron pointing the way it steps.
                let (center, reach) = (backing.center(), 7.0 * delta as f32);
                let points = vec![
                    center + vec2(-reach, -14.0),
                    center + vec2(reach, 0.0),
                    center + vec2(-reach, 14.0),
                ];
                let color = Color32::from_white_alpha(alpha(235.0));
                ui.painter()
                    .add(Shape::line(points, Stroke::new(3.0, color)));
            }
            if response.clicked() {
                self.step(&ctx, delta);
            }
        }
    }

    /// A video with no frame of its own yet: its first frame if decoded
    /// ahead, else the picture of the file just left.
    pub(super) fn video_stand_in(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        response: &egui::Response,
        path: &Path,
    ) {
        let Some(poster) = self.posters.get(path).and_then(Option::as_ref).cloned() else {
            self.draw_held(ui);
            return;
        };
        // The poster is turned as the file asks; the user's turn is added here.
        let turns = self.turns_of(path);
        let mut size = poster.size_vec2();
        if turns % 2 == 1 {
            size = vec2(size.y, size.x);
        }
        let frame_rect = self.zoom_view(ui, rect, rect, response, size, f32::INFINITY);
        let shape = turned_image(poster.id(), frame_rect, turns);
        ui.painter().add(shape.clone());
        // Held in turn if the next file isn't ready either, rather than a
        // frame from files ago.
        self.drew(path, shape, Some(poster));
    }

    /// The picture of the file just left, while the current one has none yet.
    pub(super) fn draw_held(&self, ui: &egui::Ui) {
        if let Some(held) = &self.held {
            ui.painter().add(held.shape.clone());
        }
    }

    pub(super) fn empty_state(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let palette = self.theme.palette;
        let center = rect.center();
        ui.painter().text(
            center - vec2(0.0, 30.0),
            Align2::CENTER_CENTER,
            "Ommata",
            FontId::proportional(28.0),
            palette.fg,
        );
        ui.painter().text(
            center + vec2(0.0, 4.0),
            Align2::CENTER_CENTER,
            "Drop a photo, video or audio file here",
            FontId::proportional(14.0),
            palette.muted,
        );
        let button = Rect::from_center_size(center + vec2(0.0, 48.0), vec2(120.0, 32.0));
        if ui.put(button, egui::Button::new("Open…")).clicked() {
            self.open_dialog(ui.ctx());
        }
        let settings = Rect::from_center_size(center + vec2(-56.0, 92.0), vec2(104.0, 32.0));
        if icon_label_button(ui, settings, Icon::Settings, "Settings", &palette).clicked() {
            self.page = Some(Page::Settings(SettingsTab::General));
        }
        let help = Rect::from_center_size(center + vec2(56.0, 92.0), vec2(104.0, 32.0));
        if icon_label_button(ui, help, Icon::Help, "Help", &palette).clicked() {
            self.page = Some(Page::Help(HelpTab::Keys));
        }
    }

    /// Zoom at the pointer and pan by dragging, for a picture or video frame
    /// of `out` pixels shown in `area` of the canvas `rect`. Fitting scales
    /// it up to at most `max_fit`. Returns where it goes on screen.
    pub(super) fn zoom_view(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        area: Rect,
        response: &egui::Response,
        out: Vec2,
        max_fit: f32,
    ) -> Rect {
        let fit_scale = (area.width() / out.x)
            .min(area.height() / out.y)
            .min(max_fit);
        self.fit_scale = fit_scale;
        // A window grown since the zoom was set may now need more.
        self.zoom = self.zoom.map(|zoom| clamp_zoom(zoom, fit_scale));
        let scale = self.zoom.unwrap_or(fit_scale);

        // How far the image may move on each axis: only as far as it is larger
        // than the view, so it can't be dragged off screen or away from the
        // centre when it fits.
        let overflow = |scale: f32| ((out * scale - area.size()) / 2.0).max(Vec2::ZERO);

        // Zoom at the cursor, pan by dragging an image larger than the view.
        if self.crop.is_none() {
            let (scroll, pinch, hover) = ui.input(|input| {
                (
                    input.smooth_scroll_delta.y,
                    input.zoom_delta(),
                    input.pointer.hover_pos(),
                )
            });
            let factor = (scroll * 0.0025).exp() * pinch;
            // Only when the picture is what the pointer is over, not a menu,
            // dialog or bar on top of it.
            if (factor - 1.0).abs() > 1e-4
                && response.contains_pointer()
                && let Some(pointer) = hover
            {
                let zoom = clamp_zoom(scale * factor, fit_scale);
                let anchor = pointer - rect.center() - self.pan;
                self.pan -= anchor * (zoom / scale - 1.0);
                self.zoom = Some(zoom);
            }
            let scale = self.zoom.unwrap_or(fit_scale);
            if overflow(scale) != Vec2::ZERO {
                // Drawing owns the primary button: pan with the middle one.
                let panning = if self.annotating() {
                    response.dragged_by(egui::PointerButton::Middle)
                } else {
                    response.dragged()
                };
                if panning {
                    self.pan += response.drag_delta();
                    self.zoom.get_or_insert(scale);
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                } else if response.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::Grab);
                }
            }
        }
        let scale = self.zoom.unwrap_or(fit_scale);
        let limit = overflow(scale);
        self.pan = self.pan.clamp(-limit, limit);
        Rect::from_center_size(area.center() + self.pan, out * scale)
    }

    /// The part of the canvas `rect` a photo fits in while it is cropped: clear
    /// of the edges and of the bars at the top, which would cover the handles.
    fn crop_area(&self, rect: Rect) -> Rect {
        const MARGIN: f32 = 48.0;
        let bars = self
            .top_bar_bottom
            .map_or(0.0, |bottom| bottom + self.edit_bar_extent() + 12.0);
        let mut area = rect.shrink(MARGIN);
        // In a very low window the photo keeps half the height.
        area.min.y = area.min.y.max(bars.min(rect.center().y));
        area
    }

    pub(super) fn image_canvas(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        response: &egui::Response,
        path: &Path,
    ) {
        let palette = self.theme.palette;
        let (texture, size) = match self.images.get(path) {
            Some(Slot::Ready { texture, size }) => (texture.clone(), *size),
            Some(Slot::Failed(error)) => {
                let error = error.clone();
                centered_text(
                    ui,
                    rect,
                    &format!("Can't open this image\n{error}"),
                    palette.muted,
                );
                self.held = None;
                return;
            }
            _ => {
                self.draw_held(ui);
                return;
            }
        };
        let edit = self.edits.get(path).copied().unwrap_or_default();
        // While cropping, show the whole rotated image with the crop overlaid.
        let shown = Edit {
            crop: if self.crop.is_some() { None } else { edit.crop },
            ..edit
        };
        let out = shown.output_size(size);
        let out = vec2(out[0] as f32, out[1] as f32);
        let area = if self.crop.is_some() {
            self.crop_area(rect)
        } else {
            rect
        };

        let image_rect = self.zoom_view(ui, rect, area, response, out, 1.0);

        let crop = shown
            .crop
            .unwrap_or(Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)));
        let mut mesh = Mesh::with_texture(texture.id());
        let corners = [
            image_rect.left_top(),
            image_rect.right_top(),
            image_rect.right_bottom(),
            image_rect.left_bottom(),
        ];
        let normalized = [
            crop.left_top(),
            crop.right_top(),
            crop.right_bottom(),
            crop.left_bottom(),
        ];
        for (corner, point) in corners.into_iter().zip(normalized) {
            mesh.vertices.push(egui::epaint::Vertex {
                pos: corner,
                uv: shown.to_uv(point),
                color: Color32::WHITE,
            });
        }
        mesh.indices.extend([0, 1, 2, 0, 2, 3]);
        let shape = Shape::mesh(mesh);
        ui.painter().with_clip_rect(rect).add(shape.clone());
        self.drew(path, shape, Some(texture));

        let view = markup::View {
            rect: image_rect,
            crop,
            edit: shown,
            size,
        };
        // Handled before painting, so a mark rubbed out or drawn shows in
        // the same frame.
        if self.annotating() {
            let layer = self.layers.entry(path.to_path_buf()).or_default();
            self.markup.handle(ui, response, &view, layer);
        }
        let layer = self.layers.get(path);
        self.markup.paint(ui, path, layer, &view, rect);
        if self.annotating() {
            self.markup.brush_cursor(ui, response, &view);
        }

        let palette = self.theme.palette;
        if let Some(tool) = self.crop.as_mut() {
            let rotated = edit.rotated_size(size);
            crop_ui::overlay(ui, tool, image_rect, response, rotated, &palette);
        }
    }
}
