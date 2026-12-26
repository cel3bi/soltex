//! The pictures of apps and files, fetched on a thread of their own: some take seconds.

use std::collections::HashMap;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use egui::{ColorImage, Context, TextureHandle, TextureId, TextureOptions};
use soltex_desktop::icon_of;

use crate::hub::lock;

/// How large they are drawn, in points.
const SIZE: f32 = 24.0;

type Pictures = Arc<Mutex<HashMap<String, Option<TextureHandle>>>>;

#[derive(Default)]
pub struct Icons {
    pictures: Pictures,
    wanted: Option<Sender<(String, u32)>>,
}

impl Icons {
    /// The picture of a file. `None` until it is there, and when it has none.
    pub fn of(&mut self, ctx: &Context, path: &str) -> Option<TextureId> {
        let mut pictures = lock(&self.pictures);
        if let Some(known) = pictures.get(path) {
            return known.as_ref().map(TextureHandle::id);
        }
        pictures.insert(path.to_owned(), None);
        drop(pictures);
        let size = (SIZE * ctx.pixels_per_point()).round().max(16.0) as u32;
        let wanted = self.wanted.get_or_insert_with(|| fetch(ctx.clone(), Arc::clone(&self.pictures)));
        let _ = wanted.send((path.to_owned(), size));
        None
    }
}

/// Ends once nobody can ask any more.
fn fetch(ctx: Context, pictures: Pictures) -> Sender<(String, u32)> {
    let (sender, receiver) = channel::<(String, u32)>();
    let work = move || {
        for (path, size) in receiver {
            let Some(icon) = icon_of(&path, size) else { continue };
            let side = icon.size as usize;
            let rgba: Vec<u8> = icon.pixels.as_chunks::<4>().0.iter().flat_map(|[b, g, r, a]| [*r, *g, *b, *a]).collect();
            if side == 0 || rgba.len() != side * side * 4 {
                continue;
            }
            let picture = ctx.load_texture(path.clone(), ColorImage::from_rgba_premultiplied([side, side], &rgba), TextureOptions::LINEAR);
            lock(&pictures).insert(path, Some(picture));
            ctx.request_repaint();
        }
    };
    // Without the thread every app just keeps the plain symbol.
    let _ = std::thread::Builder::new().name("app pictures".to_owned()).spawn(work);
    sender
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn a_program_has_a_picture_and_a_missing_file_has_none() {
        let ctx = Context::default();
        let mut icons = Icons::default();
        let explorer = format!(r"{}\explorer.exe", std::env::var("SystemRoot").unwrap());
        let end = Instant::now() + Duration::from_secs(20);
        assert!(icons.of(&ctx, r"C:\nothing\here.exe").is_none());
        while icons.of(&ctx, &explorer).is_none() {
            assert!(Instant::now() < end, "File Explorer has an icon");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(icons.of(&ctx, r"C:\nothing\here.exe").is_none());
    }
}
