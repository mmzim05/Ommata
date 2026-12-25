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
                let (Some(texture), Some(picture)) = (
                    self.view.texture().filter(|_| player.has_frame()),
                    VideoPicture::of(player, self.turns_of(&path)),
                ) else {
                    // Not started yet: its first frame if decoded ahead,
                    // else the frame of the video just left.
                    self.video_stand_in(ui, rect, &response, &path);
                    return;
                };
                let shown_rect =
                    self.zoom_view(ui, rect, rect, &response, picture.size, f32::INFINITY);
                // At full size for the eyedropper, so scaling blends nothing.
                let target = if eyedropper::needs_source_pixels(ui.ctx()) {
                    picture.target(Rect::from_min_size(Pos2::ZERO, picture.size), 1.0)
                } else {
                    picture.target(shown_rect, ui.ctx().pixels_per_point())
                };
                if let Some((_, player)) = &mut self.player {
                    player.set_target(target.0, target.1);
                    // A paused frame was decoded for the old size: decode it
                    // again once the zoom settles, so zooming in shows detail.
                    if player.paused && self.video_target.is_some_and(|old| old != target) {
                        self.resized_at = Some(Instant::now());
                    }
                    if let Some(at) = self.resized_at {
                        if !player.paused {
                            self.resized_at = None;
                        } else if at.elapsed() >= RESIZE_SETTLE {
                            self.resized_at = None;
                            player.refresh(player.position);
                        } else {
                            ui.ctx().request_repaint_after(RESIZE_SETTLE - at.elapsed());
                        }
                    }
                }
                self.video_target = Some(target);
                let shape = picture.shape(texture, shown_rect);
                ui.painter().add(shape.clone());
                self.drew(&path, shape, None);
                if picture.turns == 0 {
                    let frame_rect = picture.frame_rect(shown_rect);
                    self.draw_subtitles(ui, rect, frame_rect, picture.frame);
                }
                // A network file catching up: say so over the held frame.
                if let Some(done) = self
                    .player
                    .as_ref()
                    .and_then(|(_, player)| player.buffering())
                {
                    buffering_pill(ui, rect.center(), done, &palette);
                }
                if response.clicked() {
                    self.toggle_play();
                }
            }
            None => {}
        }
    }

    /// Run the colour picker's eyedropper: until it has its still of the window,
    /// the picture is drawn with its own pixels and a video holds still.
    pub(super) fn eyedrop(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let picking = eyedropper::picking(ctx);
        let sharp = eyedropper::needs_source_pixels(ctx);
        let mut ready = true;
        if let Some((_, player)) = &mut self.player
            && player.has_video()
        {
            if picking && !player.paused {
                player.set_paused(true);
                self.eyedrop_resumes = true;
            } else if !picking && std::mem::take(&mut self.eyedrop_resumes) {
                player.set_paused(false);
            }
            // The decoder rounds odd sides down.
            let whole = |shown: u32, full: usize| shown as usize + 2 > full;
            ready = match (&player.info, self.view.size()) {
                (Some(info), Some(shown)) => {
                    whole(shown[0], info.size[0]) && whole(shown[1], info.size[1])
                }
                _ => true,
            };
        }
        if (sharp || self.sharp)
            && let Some(state) = frame.wgpu_render_state()
        {
            self.view.set_sharp(state, sharp);
            if let Some(Slot::Ready { texture, .. }) =
                self.current().and_then(|path| self.images.get(path))
            {
                ommata_render::gpu::set_sharp(state, texture.id(), sharp);
            }
        }
        self.sharp = sharp;
        eyedropper::show(ctx, ready);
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

    /// Previous and next buttons over the open file.
    pub(super) fn step_arrows(&mut self, ui: &mut egui::Ui, rect: Rect) {
        if self.folder.files.len() < 2
            || self.crop.is_some()
            || self.page.is_some()
            || self.slideshow.on
        {
            return;
        }
        if let Some(delta) = nav_arrows(ui, rect, "viewer") {
            self.step(&ui.ctx().clone(), delta);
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
            self.open_dialog(ui.ctx(), OpenFor::Viewing);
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
    /// it up to at most `max_fit`. In a slideshow it always fills the canvas
    /// and stays put. Returns where it goes on screen.
    pub(super) fn zoom_view(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        area: Rect,
        response: &egui::Response,
        out: Vec2,
        max_fit: f32,
    ) -> Rect {
        let fill_scale = (area.width() / out.x).min(area.height() / out.y);
        if self.slideshow.on {
            return Rect::from_center_size(area.center(), out * fill_scale);
        }
        let fit_scale = fill_scale.min(max_fit);
        self.fit_scale = fit_scale;
        // A window grown since the zoom was set may now need more. The zoom and
        // pan asked for are kept until the user changes them: the window is
        // still fullscreen for some frames after a slideshow.
        let scale = self
            .zoom
            .map_or(fit_scale, |zoom| clamp_zoom(zoom, fit_scale));

        // How far the image may move on each axis: only as far as it is larger
        // than the view, so it can't be dragged off screen or away from the
        // centre when it fits.
        let overflow = |scale: f32| ((out * scale - area.size()) / 2.0).max(Vec2::ZERO);
        let within = |pan: Vec2, scale: f32| pan.clamp(-overflow(scale), overflow(scale));
        let mut view = (scale, within(self.pan, scale));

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
                let anchor = pointer - rect.center() - view.1;
                let pan = view.1 - anchor * (zoom / scale - 1.0);
                view = (zoom, within(pan, zoom));
                (self.zoom, self.pan) = (Some(view.0), view.1);
            }
            if overflow(view.0) != Vec2::ZERO {
                // Drawing owns the primary button: pan with the middle one.
                let panning = if self.annotating() {
                    response.dragged_by(egui::PointerButton::Middle)
                } else {
                    response.dragged()
                };
                if panning {
                    view.1 = within(view.1 + response.drag_delta(), view.0);
                    (self.zoom, self.pan) = (Some(view.0), view.1);
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                } else if response.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::Grab);
                }
            }
        }
        Rect::from_center_size(area.center() + view.1, out * view.0)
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
        let shape = edited_image(texture.id(), image_rect, &shown);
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

/// A photo's `texture` with `edit` applied (its crop, turns and flip), filling
/// `rect`.
pub(super) fn edited_image(texture: egui::TextureId, rect: Rect, edit: &Edit) -> Shape {
    let crop = edit
        .crop
        .unwrap_or(Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)));
    let corners = [
        (rect.left_top(), crop.left_top()),
        (rect.right_top(), crop.right_top()),
        (rect.right_bottom(), crop.right_bottom()),
        (rect.left_bottom(), crop.left_bottom()),
    ];
    let mut mesh = Mesh::with_texture(texture);
    for (pos, point) in corners {
        mesh.vertices.push(egui::epaint::Vertex {
            pos,
            uv: edit.to_uv(point),
            color: Color32::WHITE,
        });
    }
    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
    Shape::mesh(mesh)
}

/// How a video's frame is laid out on screen.
#[derive(Clone, Copy)]
pub(super) struct VideoPicture {
    /// Quarter turns: the file's own (phone video) and the user's.
    pub(super) turns: u8,
    /// Where the picture lies in the frame. Black bars baked into the frame
    /// are cropped away, so the window shows around the picture as around any
    /// other. Unturned only: the bars are rows and columns of the decoded
    /// frame.
    area: PictureArea,
    /// The size of the decoded frame.
    pub(super) frame: Vec2,
    /// The size of the picture as shown: cropped and turned.
    pub(super) size: Vec2,
}

impl VideoPicture {
    /// The layout of `player`'s video with the user's `turns`; `None` until
    /// the file is open.
    pub(super) fn of(player: &Player, turns: u8) -> Option<Self> {
        let info = player.info.as_ref()?;
        let turns = (info.turns + turns) % 4;
        let area = player
            .picture_area()
            .filter(|_| turns == 0)
            .unwrap_or(PictureArea::FULL);
        let frame = vec2(info.size[0] as f32, info.size[1] as f32);
        let mut size = vec2(
            frame.x * (area.right - area.left),
            frame.y * (area.bottom - area.top),
        );
        if turns % 2 == 1 {
            size = vec2(size.y, size.x);
        }
        Some(Self {
            turns,
            area,
            frame,
            size,
        })
    }

    /// The whole frame, bars included, reaching past the picture at `shown`.
    pub(super) fn frame_rect(&self, shown: Rect) -> Rect {
        let area = self.area;
        let size = vec2(
            shown.width() / (area.right - area.left),
            shown.height() / (area.bottom - area.top),
        );
        Rect::from_min_size(
            pos2(
                shown.left() - area.left * size.x,
                shown.top() - area.top * size.y,
            ),
            size,
        )
    }

    /// The size in pixels to decode at for the picture to fill `shown`,
    /// zoomed in or not; the decoder never goes past the video's own
    /// resolution. It decodes before turning, so a quarter turn swaps the
    /// sides.
    pub(super) fn target(&self, shown: Rect, pixels_per_point: f32) -> (u32, u32) {
        let size = self.frame_rect(shown).size() * pixels_per_point;
        let (width, height) = (size.x as u32, size.y as u32);
        if self.turns % 2 == 1 {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// The picture from the frame's `texture`, filling `shown`.
    pub(super) fn shape(&self, texture: egui::TextureId, shown: Rect) -> Shape {
        if self.area == PictureArea::FULL {
            turned_image(texture, shown, self.turns)
        } else {
            cropped(texture, shown, self.area)
        }
    }
}
