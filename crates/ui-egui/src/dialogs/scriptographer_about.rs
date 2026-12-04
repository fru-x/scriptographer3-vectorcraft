//! About Scriptographer, from the Scriptographer panel's menu, as the original Scriptographer had
//! its About: the Paper.js logo, the Paper.js version scripts run with, who made it, and links. A
//! link opens in the browser ([`pump`]).

use std::sync::{Arc, OnceLock};

use craft::ui::buttons::Link;
use craft::ui::contract::{Gap, Show as _, ShowContainer as _, clicked};
use craft::ui::dialog::{Dialog, DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::display::{Picture, PictureSize, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{ThumbPoints, ThumbSize};
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::style::TypeRole;
use egui::{Color32, ColorImage, Ui};
use serde_json::{Value, json};

use crate::VectorcraftApp;

pub const KIND: &str = "scriptographerAbout";

/// The Paper.js logo.
const LOGO: &[u8] = include_bytes!("../../../../assets/scriptographer/paper-js.png");

/// The links About shows, as the old one did.
const LINKS: [&str; 2] = ["https://paperjs.org", "https://scriptographer.org"];

/// The key the logo's texture is stored under.
const LOGO_KEY: u64 = 0x5347_5241_5048_4552;

/// The logo on the white it is drawn for, with a margin around it, decoded on first use (one
/// transparent pixel if it couldn't be, which a test rules out).
fn logo() -> Arc<ColorImage> {
    static IMAGE: OnceLock<Arc<ColorImage>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            let Ok(img) = craft_image_codecs::decode_as(craft_image_codecs::Format::Png, LOGO) else {
                return Arc::new(ColorImage::filled([1, 1], Color32::TRANSPARENT));
            };
            let (w, h) = (img.width() as usize, img.height() as usize);
            let logo = ColorImage::from_rgba_unmultiplied([w, h], &img.to_rgba8());
            Arc::new(on_white(&logo, w / 16))
        })
        .clone()
}

/// `image` on a white square with rounded corners, with `margin` pixels around it, as the logo is
/// drawn on white.
fn on_white(image: &ColorImage, margin: usize) -> ColorImage {
    let [w, h] = image.size;
    let side = w.max(h) + 2 * margin;
    let (ox, oy) = ((side - w) / 2, (side - h) / 2);
    let mut out = ColorImage::filled([side, side], Color32::TRANSPARENT);
    // The corners' radius, an eighth of a 96 pt logo's frame.
    let r = side as f32 / 12.0;
    for y in 0..side {
        for x in 0..side {
            // How far outside the rounded square the pixel's centre lies, for its coverage.
            let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
            let (dx, dy) = ((r - cx).max(cx - (side as f32 - r)).max(0.0), (r - cy).max(cy - (side as f32 - r)).max(0.0));
            let coverage = (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            if coverage == 0.0 {
                continue;
            }
            let mut rgb = [255u8; 3];
            if let Some(src) =
                x.checked_sub(ox).zip(y.checked_sub(oy)).filter(|(sx, sy)| *sx < w && *sy < h).map(|(sx, sy)| image.pixels[sy * w + sx])
            {
                let a = u16::from(src.a());
                let s = src.to_srgba_unmultiplied();
                rgb = [0, 1, 2].map(|i| ((u16::from(s[i]) * a + 255 * (255 - a)) / 255) as u8);
            }
            out.pixels[y * side + x] = Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], (coverage * 255.0).round() as u8);
        }
    }
    out
}

/// About Scriptographer on the dialog host. Its body has no app, so it keeps the link the user
/// clicked for [`pump`].
pub(crate) struct About {
    link: Option<&'static str>,
}

impl StackDialog for About {
    type Result = ();

    fn id(&self) -> DialogId {
        dialog_id(KIND)
    }

    fn key(&self) -> Option<&str> {
        Some(KIND)
    }

    fn show(&mut self, ui: &mut Ui, _: &DialogStack) -> Option<DialogResult<()>> {
        let mut link = None;
        let buttons = [FooterButton::new(tl!("Close"), DialogRole::Accept)];
        let shown = Dialog::new(tl!("About Scriptographer")).buttons(buttons).roomy(true).show(ui, |ui, _| {
            // The logo at 96 pt on its white frame, a section's gap from the text.
            Row::new().gap(Gap::Section).show(ui, |ui, _| {
                let image = || (*logo()).clone();
                Picture::new("Paper.js", LOGO_KEY, image).extent(PictureSize::Thumb(ThumbSize::Custom(ThumbPoints::new(96)))).show(ui);
                // The name and what it is, then the credit and the links, each a section apart, as
                // the old About had them.
                Stack::new().gap(Gap::Section).show(ui, |ui, _| {
                    Stack::new().gap(Gap::Tight).show(ui, |ui, _| {
                        Text::new("Scriptographer").role(TypeRole::Display).show(ui);
                        let version = vectorcraft_scriptographer::paper_version();
                        Text::new(crate::i18n::fmt(tl!("Scripting with Paper.js {version}"), &[("version", version)]))
                            .role(TypeRole::BodyLarge)
                            .show(ui);
                    });
                    Text::new(tl!("Paper.js by Jürg Lehni and Jonathan Puckey")).role(TypeRole::BodyLarge).show(ui);
                    Stack::new().gap(Gap::None).show(ui, |ui, _| {
                        for url in LINKS {
                            if clicked(&Link::new(url.trim_start_matches("https://")).show(ui)) {
                                link = Some(url);
                            }
                        }
                    });
                });
            });
        });
        self.link = link.or(self.link);
        shown.output.result(|| ())
    }

    fn confirm(&mut self, _: &egui::Context) -> Option<()> {
        Some(())
    }
}

/// `ui.scriptographerAbout`: opens About Scriptographer.
pub(crate) fn open(app: &mut VectorcraftApp) -> Result<Value, String> {
    let host = app.dialogs().ok_or("no window to show the dialog in")?;
    host.with(|h| h.open(About { link: None }));
    Ok(json!({ "dialog": KIND }))
}

/// Each frame: opens the link the user clicked in About Scriptographer, and forgets the dialog once
/// closed.
pub(crate) fn pump(app: &mut VectorcraftApp, _ctx: &egui::Context) {
    let Some(host) = app.dialogs() else {
        return;
    };
    let link = host.with(|h| {
        let _ = h.take::<About>();
        h.get_mut::<About>().and_then(|d| d.link.take())
    });
    if let Some(url) = link {
        app.open_url(url);
    }
}

#[cfg(test)]
#[test]
fn the_logo_decodes() {
    assert!(logo().size[0] > 146, "the logo, with its margin: {:?}", logo().size);
}
