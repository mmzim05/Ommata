//! Installed fonts for text subtitles: listed by fontconfig (`fc-list`) in
//! the background, and the chosen one installed in egui as its own family.

use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

/// The egui font family text subtitles are drawn in once a font is chosen;
/// egui's own fonts follow it for characters the font lacks.
pub const FAMILY: &str = "subtitle";

/// An installed font family and the file of its regular face.
#[derive(Clone, Debug)]
pub struct SystemFont {
    pub family: String,
    file: PathBuf,
    index: u32,
}

static INSTALLED: OnceLock<Vec<SystemFont>> = OnceLock::new();
static LISTING: AtomicBool = AtomicBool::new(false);

/// The installed font families by name, once listed; the first call starts
/// listing them and `ctx` repaints when they are ready.
pub fn installed(ctx: &egui::Context) -> Option<&'static [SystemFont]> {
    if let Some(fonts) = INSTALLED.get() {
        return Some(fonts);
    }
    if !LISTING.swap(true, Relaxed) {
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("fonts".into())
            .spawn(move || {
                let _ = INSTALLED.set(list());
                ctx.request_repaint();
            });
        if let Err(error) = spawned {
            eprintln!("ommata: font list thread: {error}");
            let _ = INSTALLED.set(Vec::new());
        }
    }
    None
}

/// Ask fontconfig for every family's faces and keep each family's most
/// regular one. Fonts egui can't read (bitmap formats) are left out.
fn list() -> Vec<SystemFont> {
    let output = std::process::Command::new("fc-list")
        .args(["--format", "%{family[0]}\t%{style[0]}\t%{index}\t%{file}\n"])
        .output();
    let text = match output {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).into_owned()
        }
        Ok(output) => {
            eprintln!("ommata: fc-list failed: {}", output.status);
            return Vec::new();
        }
        Err(error) => {
            eprintln!("ommata: fc-list: {error}");
            return Vec::new();
        }
    };
    let mut faces: Vec<(SystemFont, u8)> = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            let (family, style, index, file) = (
                fields.next()?,
                fields.next()?,
                fields.next()?,
                fields.next()?,
            );
            let extension = file.rsplit('.').next()?.to_ascii_lowercase();
            if !["ttf", "otf", "ttc", "otc"].contains(&extension.as_str()) || family.is_empty() {
                return None;
            }
            let font = SystemFont {
                family: family.to_string(),
                file: PathBuf::from(file),
                index: index.parse().ok()?,
            };
            Some((font, style_rank(style)))
        })
        .collect();
    faces.sort_by(|(a, a_rank), (b, b_rank)| {
        a.family
            .to_lowercase()
            .cmp(&b.family.to_lowercase())
            .then(a_rank.cmp(b_rank))
    });
    faces.dedup_by(|(later, _), (kept, _)| later.family == kept.family);
    faces.into_iter().map(|(font, _)| font).collect()
}

/// How far a face is from the family's plain one: lower is plainer.
fn style_rank(style: &str) -> u8 {
    let style = style.to_lowercase();
    match style.as_str() {
        "regular" => 0,
        "book" | "normal" | "roman" => 1,
        "medium" => 2,
        _ if style.contains("italic") || style.contains("oblique") => 9,
        _ if style.contains("bold") || style.contains("black") => 8,
        _ => 5,
    }
}

/// egui's fonts plus `font` as the subtitle family.
pub fn definitions(font: &SystemFont) -> std::io::Result<egui::FontDefinitions> {
    let mut definitions = egui::FontDefinitions::default();
    let mut data = egui::FontData::from_owned(std::fs::read(&font.file)?);
    data.index = font.index;
    definitions.font_data.insert(FAMILY.into(), Arc::new(data));
    let mut family = vec![FAMILY.to_string()];
    family.extend(
        definitions
            .families
            .get(&egui::FontFamily::Proportional)
            .cloned()
            .unwrap_or_default(),
    );
    definitions
        .families
        .insert(egui::FontFamily::Name(FAMILY.into()), family);
    Ok(definitions)
}

#[cfg(test)]
mod tests {
    #[test]
    fn plain_faces_come_first() {
        assert!(super::style_rank("Regular") < super::style_rank("Medium"));
        assert!(super::style_rank("Medium") < super::style_rank("Bold Italic"));
        assert!(super::style_rank("Light") < super::style_rank("Bold"));
    }
}
