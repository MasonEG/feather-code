//! One-color line icons, drawn from small SVG bodies in a 16x16 box.
use fltk::{enums::Color, image::SvgImage, prelude::*};
use std::{
    cell::RefCell,
    collections::{hash_map::Entry, HashMap},
};

macro_rules! pending {
    () => {
        r#"<path d="M8 2.500A5.500 5.500 0 1 1 2.500 8"/>"#
    };
}

macro_rules! spinner_frames {
    ($($angle:literal)*) => {
        [$(concat!(r#"<g transform="rotate("#, $angle, r#" 8 8)">"#, pending!(), "</g>")),*]
    };
}

pub const PLUS: &str = r#"<path d="M8 2.500V13.500M2.500 8H13.500"/>"#;
pub const MENU: &str = r#"<path d="M2.800 4.500H13.200M2.800 8H13.200M2.800 11.500H13.200"/>"#;
pub const SEND: &str = r#"<path stroke-width="1.700" d="M8 13V3M3.800 7.200L8 3L12.200 7.200"/>"#;
pub const DOWN: &str = r#"<path d="M8 3V13M3.800 8.800L8 13L12.200 8.800"/>"#;
pub const STOP: &str =
    r#"<rect x="4" y="4" width="8" height="8" rx="1.800" fill="COLOR" stroke="none"/>"#;
pub const EMOJI: &str = r#"<circle cx="8" cy="8" r="6.300"/><path d="M5.300 9.600C6.400 11.500 9.600 11.500 10.700 9.600"/>
<g fill="COLOR" stroke="none"><circle cx="5.800" cy="6.400" r="0.950"/><circle cx="10.200" cy="6.400" r="0.950"/></g>"#;
pub const EXPAND: &str = r#"<path d="M9.500 2.500H13.500V6.500M13.300 2.700L9.300 6.700M6.500 13.500H2.500V9.500M2.700 13.300L6.700 9.300"/>"#;
pub const COLLAPSE: &str = r#"<path d="M13.500 6.500H9.500V2.500M9.700 6.300L13.500 2.500M2.500 9.500H6.500V13.500M6.300 9.700L2.500 13.500"/>"#;
pub const FOLDER: &str = r#"<path d="M1.500 4C1.500 3.200 2 2.800 2.800 2.800H6L8 4.800H13.200C14 4.800 14.500 5.300 14.500 6.100V12C14.500 12.800 14 13.300 13.200 13.300H2.800C2 13.300 1.500 12.800 1.500 12Z"/>"#;
pub const CHECK: &str = r#"<circle cx="8" cy="8" r="6.300" fill="COLOR" fill-opacity="0.180"/><path d="M5.200 8.300L7.200 10.200L10.900 6.200"/>"#;
pub const BRANCH: &str = r#"<circle cx="4.500" cy="3.500" r="1.700"/><circle cx="4.500" cy="12.500" r="1.700"/><circle cx="11.500" cy="5.500" r="1.700"/><path d="M4.500 5.200V10.800M11.500 7.200C11.500 9.500 8 9 4.800 10.800"/>"#;
pub const TASKS: &str = r#"<rect x="5.500" y="1.800" width="5" height="3.700" rx="1"/><rect x="1.500" y="10.500" width="5" height="3.700" rx="1"/><rect x="9.500" y="10.500" width="5" height="3.700" rx="1"/><path d="M8 5.500V8M4 10.500V8H12V10.500"/>"#;
pub const CLOSE: &str = r#"<path d="M4 4L12 12M12 4L4 12"/>"#;
/// The states of a step: a dot in a soft ring, an exclamation mark in a circle, an open ring.
pub const DONE: &str = r#"<circle cx="8" cy="8" r="6.500" fill="COLOR" fill-opacity="0.220" stroke="none"/>
<circle cx="8" cy="8" r="3" fill="COLOR" stroke="none"/>"#;
pub const FAILED: &str = r#"<circle cx="8" cy="8" r="6.300" fill="COLOR" fill-opacity="0.180"/>
<path stroke-width="1.600" d="M8 4.800V8.600M8 11.100V11.150"/>"#;
pub const PENDING: &str = pending!();

/// `PENDING` at every twelfth of a turn, for a step that is running.
pub const SPINNER: [&str; 12] = spinner_frames!(0 30 60 90 120 150 180 210 240 270 300 330);

/// The SVG file for a body, where `COLOR` stands for the color.
pub fn svg(body: &str, (r, g, b): (u8, u8, u8)) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><g fill="none" stroke="COLOR" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round">{body}</g></svg>"#
    )
    .replace("COLOR", &format!("#{r:02x}{g:02x}{b:02x}"))
}

type Key = (&'static str, (u8, u8, u8), i32);

thread_local! {
    static CACHE: RefCell<HashMap<Key, SvgImage>> = RefCell::new(HashMap::new());
}

/// Draws an icon in a size x size box at (x, y) in `color`.
pub fn draw(body: &'static str, x: i32, y: i32, size: i32, color: Color) {
    if size <= 0 {
        return;
    }
    let key = (body, color.to_rgb(), size);
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() > 128 {
            cache.clear();
        }
        let image = match cache.entry(key) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                let Ok(mut image) = SvgImage::from_data(&svg(body, key.1)) else {
                    return;
                };
                image.scale(size, size, true, true);
                e.insert(image)
            }
        };
        image.draw(x, y, size, size);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_loads() {
        for body in [
            PLUS, MENU, SEND, STOP, EMOJI, EXPAND, COLLAPSE, FOLDER, CLOSE, DONE, FAILED, PENDING,
            CHECK, BRANCH, TASKS,
        ]
        .into_iter()
        .chain(SPINNER)
        {
            let svg = svg(body, (200, 120, 40));
            assert!(!svg.contains("COLOR"), "{body}");
            assert!(SvgImage::from_data(&svg).is_ok(), "{body}");
        }
    }
}
