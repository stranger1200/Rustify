//! Remote images (cover art, avatars) through the shared [`Loader`].
//!
//! **Why `WebApi::get_image` and not GPUI's `img("https://…")`.** `get_image`
//! has an on-disk cache that the druid app shares (same cache directory), so
//! covers the user has already seen cost no network at all, and it sends
//! requests through the app's one ureq agent (proxy settings, timeouts). The
//! decode callback only sniffs the format and wraps the bytes in a
//! [`gpui::Image`]; GPUI decodes and uploads it lazily on first paint, off the
//! first-load path. Going through the `Loader` gives images the same
//! cache-forever behaviour as pages: once loaded, a cover never loads again
//! for the life of the process, however often the view showing it is rebuilt.
//! (`img(url)` would also need a reqwest `HttpClient` installed and has no
//! disk cache.) Only Spotify's CDN is contacted; `WebApi` sends no
//! credentials to hosts outside `*.spotify.com`.
//!
//! Use [`Cover`], a small view: create it once per image and keep the entity.

use std::{sync::Arc, time::Duration};

use gpui::{
    Context, Entity, IntoElement, ObjectFit, Pixels, Render, Styled as _, StyledImage as _, Window,
    div, img, rgb,
};
use gpui::{Image, ImageFormat, ParentElement as _};
use rustify_model::error::Error;
use rustify_services::webapi::WebApi;

use crate::{
    loader::{Loader, Resource, Slot},
    theme,
};

/// An image by URL. Key: the full image URL. Never refreshed.
pub struct ImageResource;

impl Resource for ImageResource {
    type Value = Arc<Image>;
    // Spotify image URLs are content-addressed, so a loaded one never changes.
    const TTL: Duration = Duration::MAX;

    fn fetch(url: &str) -> Result<Self::Value, Error> {
        WebApi::global().get_image(Arc::from(url), |bytes| {
            sniff_format(bytes)
                .map(|format| Arc::new(Image::from_bytes(format, bytes.to_vec())))
                .ok_or("unrecognised image format")
        })
    }
}

/// Image format from the magic bytes. Spotify serves JPEG, PNG and WebP.
fn sniff_format(bytes: &[u8]) -> Option<ImageFormat> {
    match bytes {
        [0xFF, 0xD8, 0xFF, ..] => Some(ImageFormat::Jpeg),
        [0x89, b'P', b'N', b'G', ..] => Some(ImageFormat::Png),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some(ImageFormat::Webp),
        _ => None,
    }
}

/// How a [`Cover`] is clipped.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CoverShape {
    /// Playlists, albums: a small rounded square.
    Square,
    /// Artists, profiles: a circle.
    #[allow(dead_code)] // for the artist pages
    Round,
}

/// A square image that fills in when its bytes arrive; a grey placeholder
/// until then, or for good when there is no URL.
pub struct Cover {
    slot: Option<Entity<Slot<Arc<Image>>>>,
    size: Pixels,
    shape: CoverShape,
}

impl Cover {
    pub fn new(url: Option<&str>, size: Pixels, shape: CoverShape, cx: &mut Context<Self>) -> Self {
        let slot = url.map(|url| {
            let slot = Loader::get::<ImageResource>(url, cx);
            cx.observe(&slot, |_, _, cx| cx.notify()).detach();
            slot
        });
        Self { slot, size, shape }
    }
}

impl Render for Cover {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let image = self
            .slot
            .as_ref()
            .and_then(|slot| slot.read(cx).value().cloned());
        let frame = div().size(self.size).flex_none().overflow_hidden();
        let frame = match self.shape {
            CoverShape::Square => frame.rounded(gpui::px(4.)),
            CoverShape::Round => frame.rounded_full(),
        };
        match image {
            // `overflow_hidden` clips to the frame's rectangle, not its rounded
            // corners, so the image is rounded itself.
            Some(image) => {
                let picture = img(image).size_full().object_fit(ObjectFit::Cover);
                let picture = match self.shape {
                    CoverShape::Square => picture.rounded(gpui::px(4.)),
                    CoverShape::Round => picture.rounded_full(),
                };
                frame.child(picture)
            }
            None => frame.bg(rgb(theme::ELEVATED)),
        }
    }
}
