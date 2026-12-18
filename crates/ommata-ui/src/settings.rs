//! User settings, stored as `key = value` lines in
//! `$XDG_CONFIG_HOME/ommata/settings.conf`.

use crate::keys::Keymap;
use std::path::PathBuf;

/// User preferences.
#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    /// Tags toggled with 1 to 9 (by default), `/` between levels; empty
    /// when unset.
    pub quick_tags: [String; 9],
    /// Keyboard shortcuts.
    pub keys: Keymap,
    /// Look for a new release each time ommata starts.
    pub check_updates: bool,
    /// Draw the seek bar as the audio waveform (falls back to a plain bar
    /// when off or when the video has no audio).
    pub waveform: bool,
    /// One continuous filled shape instead of separate bars.
    pub wave_filled: bool,
    /// Bar height in px for silence.
    pub wave_min: f32,
    /// Bar height in px for the loudest part.
    pub wave_max: f32,
    /// 0 = raw levels, 1 = heavily smoothed.
    pub wave_smooth: f32,
    /// Subtitle size, 1 = normal.
    pub subtitle_size: f32,
    /// Font family of text subtitles, as fontconfig names it; empty for
    /// Ommata's own font.
    pub subtitle_font: String,
    /// Colour of text subtitles.
    pub subtitle_color: [u8; 3],
    /// Colour of the outline around text subtitles.
    pub subtitle_outline_color: [u8; 3],
    /// Outline width, 1 = normal, 0 = none.
    pub subtitle_outline: f32,
    /// Opacity of the dark box behind text subtitles, 0 = none.
    pub subtitle_background: f32,
    /// Which file a slideshow shows next.
    pub slideshow_order: SlideshowOrder,
    /// Seconds a photo stays up in a slideshow.
    pub slideshow_seconds: f32,
    /// What the screen is filled with behind a slideshow's pictures.
    pub slideshow_background: [u8; 3],
    /// How a slideshow moves from one file to the next.
    pub slideshow_transition: Transition,
    /// Seconds a fade or slide takes; a cut takes none.
    pub slideshow_transition_seconds: f32,
}

/// How a slideshow moves on to the next file.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Transition {
    /// The next file replaces the shown one at once.
    Cut,
    /// The next file fades in over the shown one.
    #[default]
    Fade,
    /// The next file slides in from the right, pushing the shown one out.
    Slide,
    /// A different one of the others each time.
    Random,
}

impl Transition {
    pub const ALL: [Transition; 4] = [
        Transition::Cut,
        Transition::Fade,
        Transition::Slide,
        Transition::Random,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Transition::Cut => "Cut",
            Transition::Fade => "Fade",
            Transition::Slide => "Slide",
            Transition::Random => "Random",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Transition::Cut => "cut",
            Transition::Fade => "fade",
            Transition::Slide => "slide",
            Transition::Random => "random",
        }
    }

    fn from_name(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|transition| transition.name() == name)
            .unwrap_or_default()
    }
}

/// The order of a slideshow.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SlideshowOrder {
    /// Each file at random, none twice before every file has been shown.
    Random,
    /// By date (the file's modified time), from the open file.
    #[default]
    Sequential,
}

/// Yellow subtitles, as the old Yellow style drew them.
const YELLOW: [u8; 3] = [255, 228, 64];

/// A colour as `#rrggbb`.
fn hex(color: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", color[0], color[1], color[2])
}

/// A `#rrggbb` colour.
fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(digits.get(at..at + 2)?, 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            quick_tags: Default::default(),
            keys: Keymap::default(),
            check_updates: true,
            waveform: true,
            wave_filled: false,
            wave_min: 3.0,
            wave_max: 22.0,
            wave_smooth: 0.3,
            subtitle_size: 1.0,
            subtitle_font: String::new(),
            subtitle_color: [255, 255, 255],
            subtitle_outline_color: [0, 0, 0],
            subtitle_outline: 1.0,
            subtitle_background: 0.0,
            slideshow_order: SlideshowOrder::Sequential,
            slideshow_seconds: 5.0,
            slideshow_background: [0, 0, 0],
            slideshow_transition: Transition::Fade,
            slideshow_transition_seconds: 0.6,
        }
    }
}

/// `$XDG_CONFIG_HOME`, or `~/.config`.
pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
}

/// `name` in Ommata's config folder.
pub fn config_file(name: &str) -> Option<PathBuf> {
    Some(config_dir()?.join("ommata").join(name))
}

fn path() -> Option<PathBuf> {
    config_file("settings.conf")
}

/// Where versions before the rename to Ommata kept the settings.
fn old_path() -> Option<PathBuf> {
    Some(config_dir()?.join("omalens/settings.conf"))
}

impl Settings {
    /// Read the settings file; missing files and bad values fall back to
    /// the defaults.
    pub fn load() -> Self {
        [path(), old_path()]
            .into_iter()
            .flatten()
            .find_map(|file| std::fs::read_to_string(file).ok())
            .map_or_else(Self::default, |text| Self::parse(&text))
    }

    /// Settings from the file's `key = value` lines.
    fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            let key = key.trim();
            if settings.keys.read_setting(key, value) {
                continue;
            }
            if let Some(slot) = key
                .strip_prefix("quick_tag_")
                .and_then(|number| number.parse::<usize>().ok())
                .and_then(|number| number.checked_sub(1))
                .and_then(|index| settings.quick_tags.get_mut(index))
            {
                *slot = value.to_string();
                continue;
            }
            match key {
                "check_updates" => settings.check_updates = value != "false",
                "waveform" => settings.waveform = value != "false",
                "wave_style" => settings.wave_filled = value == "filled",
                "wave_min" => settings.wave_min = value.parse().unwrap_or(settings.wave_min),
                "wave_max" => settings.wave_max = value.parse().unwrap_or(settings.wave_max),
                "wave_smooth" => {
                    settings.wave_smooth = value.parse().unwrap_or(settings.wave_smooth);
                }
                // The fixed styles of 0.5.5 and before.
                "subtitle_style" => match value {
                    "box" => {
                        settings.subtitle_outline = 0.0;
                        settings.subtitle_background = 0.75;
                    }
                    "yellow" => settings.subtitle_color = YELLOW,
                    _ => {}
                },
                "subtitle_size" => {
                    settings.subtitle_size = value.parse().unwrap_or(settings.subtitle_size);
                }
                "subtitle_font" => settings.subtitle_font = value.to_string(),
                "subtitle_color" => {
                    settings.subtitle_color = parse_hex(value).unwrap_or(settings.subtitle_color);
                }
                "subtitle_outline_color" => {
                    settings.subtitle_outline_color =
                        parse_hex(value).unwrap_or(settings.subtitle_outline_color);
                }
                "subtitle_outline" => {
                    settings.subtitle_outline = value.parse().unwrap_or(settings.subtitle_outline);
                }
                "subtitle_background" => {
                    settings.subtitle_background =
                        value.parse().unwrap_or(settings.subtitle_background);
                }
                "slideshow_order" => {
                    settings.slideshow_order = match value {
                        "random" => SlideshowOrder::Random,
                        _ => SlideshowOrder::Sequential,
                    };
                }
                "slideshow_seconds" => {
                    settings.slideshow_seconds =
                        value.parse().unwrap_or(settings.slideshow_seconds);
                }
                "slideshow_background" => {
                    settings.slideshow_background =
                        parse_hex(value).unwrap_or(settings.slideshow_background);
                }
                "slideshow_transition" => {
                    settings.slideshow_transition = Transition::from_name(value);
                }
                "slideshow_transition_seconds" => {
                    settings.slideshow_transition_seconds = value
                        .parse()
                        .unwrap_or(settings.slideshow_transition_seconds);
                }
                _ => {}
            }
        }
        settings.clamp()
    }

    /// Keep every value inside the range the settings UI offers.
    pub fn clamp(mut self) -> Self {
        self.wave_max = self.wave_max.clamp(2.0, 40.0);
        self.wave_min = self.wave_min.clamp(1.0, self.wave_max);
        self.wave_smooth = self.wave_smooth.clamp(0.0, 1.0);
        self.subtitle_size = self.subtitle_size.clamp(0.5, 2.0);
        self.subtitle_outline = self.subtitle_outline.clamp(0.0, 3.0);
        self.subtitle_background = self.subtitle_background.clamp(0.0, 1.0);
        self.slideshow_seconds = self.slideshow_seconds.clamp(1.0, 60.0);
        self.slideshow_transition_seconds = self.slideshow_transition_seconds.clamp(0.1, 3.0);
        self
    }

    /// Write the settings file, creating its directory if needed.
    pub fn save(&self) -> std::io::Result<()> {
        let Some(file) = path() else { return Ok(()) };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(file, self.to_text())
    }

    /// The settings file's text.
    fn to_text(&self) -> String {
        let quick: String = self
            .quick_tags
            .iter()
            .enumerate()
            .map(|(index, tag)| format!("quick_tag_{} = {}\n", index + 1, tag.trim()))
            .collect();
        quick
            + &format!(
                "check_updates = {}\nwaveform = {}\nwave_style = {}\nwave_min = {}\n\
                 wave_max = {}\nwave_smooth = {}\nsubtitle_size = {}\nsubtitle_font = {}\n\
                 subtitle_color = {}\nsubtitle_outline_color = {}\nsubtitle_outline = {}\n\
                 subtitle_background = {}\nslideshow_order = {}\nslideshow_seconds = {}\n\
                 slideshow_background = {}\nslideshow_transition = {}\n\
                 slideshow_transition_seconds = {}\n",
                self.check_updates,
                self.waveform,
                if self.wave_filled { "filled" } else { "bars" },
                self.wave_min,
                self.wave_max,
                self.wave_smooth,
                self.subtitle_size,
                self.subtitle_font.trim(),
                hex(self.subtitle_color),
                hex(self.subtitle_outline_color),
                self.subtitle_outline,
                self.subtitle_background,
                match self.slideshow_order {
                    SlideshowOrder::Random => "random",
                    SlideshowOrder::Sequential => "sequential",
                },
                self.slideshow_seconds,
                hex(self.slideshow_background),
                self.slideshow_transition.name(),
                self.slideshow_transition_seconds
            )
            + &self.keys.to_settings()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_text() {
        let mut settings = Settings::default();
        settings.quick_tags[0] = "Shot/Establishing".into();
        settings.quick_tags[4] = "Shot/Motion".into();
        settings.check_updates = false;
        settings.wave_filled = true;
        settings.subtitle_size = 1.4;
        settings.subtitle_font = "Noto Sans".into();
        settings.subtitle_color = [255, 228, 64];
        settings.subtitle_outline_color = [10, 20, 30];
        settings.subtitle_outline = 1.5;
        settings.subtitle_background = 0.5;
        settings.slideshow_order = SlideshowOrder::Random;
        settings.slideshow_seconds = 8.0;
        settings.slideshow_background = [20, 30, 40];
        settings.slideshow_transition = Transition::Slide;
        settings.slideshow_transition_seconds = 1.2;
        settings.keys.set(crate::keys::Action::Mute, Vec::new());
        assert_eq!(Settings::parse(&settings.to_text()), settings);
    }

    #[test]
    fn old_subtitle_styles_carry_over() {
        let boxed = Settings::parse("subtitle_style = box\n");
        assert_eq!(boxed.subtitle_outline, 0.0);
        assert_eq!(boxed.subtitle_background, 0.75);
        let yellow = Settings::parse("subtitle_style = yellow\n");
        assert_eq!(yellow.subtitle_color, YELLOW);
    }

    #[test]
    fn reads_quick_tags_by_number() {
        let settings = Settings::parse(
            "quick_tag_2 = Shot/Action\nquick_tag_10 = ignored\nquick_tag_0 = no\n",
        );
        assert_eq!(settings.quick_tags[1], "Shot/Action");
        assert!(
            settings
                .quick_tags
                .iter()
                .enumerate()
                .all(|(index, tag)| index == 1 || tag.is_empty())
        );
    }
}
