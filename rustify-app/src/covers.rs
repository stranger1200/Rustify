//! Home page: a grid of album cards with real Spotify CDN cover art.
//!
//! Cover hashes come from Spotify's public oEmbed endpoint
//! (`https://open.spotify.com/oembed?url=https://open.spotify.com/album/<id>`),
//! which needs no auth. The same hash is served at several sizes by changing
//! the size prefix: `ab67616d00004851` (64px), `ab67616d00001e02` (300px),
//! `ab67616d0000b273` (640px).

use gpui::{
    Context, InteractiveElement as _, IntoElement, ObjectFit, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement as _, Styled, StyledImage as _, Window, div, img, px, rgb,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

pub const ALBUMS: &[(&str, &str, &str)] = &[
    ("1e81bff9807a9e629fce5ade", "Discovery", "Daft Punk"),
    ("dc30583ba717007b00cceb25", "Abbey Road", "The Beatles"),
    ("57df7ce0eac715cf70e519a7", "Rumours", "Fleetwood Mac"),
    (
        "9b9b36b0e22870b9f542d937",
        "Random Access Memories",
        "Daft Punk",
    ),
    ("32a7d87248d1b75463483df5", "Thriller", "Michael Jackson"),
    (
        "db216ca805faf5fe35df4ee6",
        "The Dark Side of the Moon",
        "Pink Floyd",
    ),
    ("c8b444df094279e70d0ed856", "OK Computer", "Radiohead"),
    ("8db37bc9a58543471bee78c5", "Lemonade", "Beyoncé"),
    ("f907de96b9a4fbc04accc0d5", "Scorpion", "Drake"),
    ("8863bc11d2aa12b54f5aeb36", "After Hours", "The Weeknd"),
    ("49d694203245f241a1bcaa72", "Un Verano Sin Ti", "Bad Bunny"),
    ("4b10d0325d3f46b212091eaa", "Human After All", "Daft Punk"),
    ("3bd1de7368f5f1efd1d787b3", "Zach Bryan", "Zach Bryan"),
    ("e175a19e530c898d167d39bf", "Nevermind", "Nirvana"),
    (
        "828e52cfb7bf22869349799e",
        "Wish You Were Here",
        "Pink Floyd",
    ),
    ("2c5b24ecfa39523a75c993c4", "Global Warming", "Pitbull"),
    ("34ef8f7d06cf2fc2146f420a", "Sgt. Pepper's", "The Beatles"),
    (
        "baf89eb11ec7c657805d2da0",
        "Whenever You Need Somebody",
        "Rick Astley",
    ),
    ("c5649add07ed3720be9d5526", "Blonde", "Frank Ocean"),
    ("a91c10fe9472d9bd89802e5a", "SOUR", "Olivia Rodrigo"),
    ("95f754318336a07e85ec59bc", "folklore", "Taylor Swift"),
    ("69a3c061676c2020adfe8315", "RENAISSANCE", "Beyoncé"),
    ("36c5417732e53e23cb219246", "MTV Unplugged", "Nirvana"),
    (
        "50a3147b4edd7701a876c6ce",
        "When We All Fall Asleep",
        "Billie Eilish",
    ),
    ("548f7ec52da7313de0c5e4a0", "YHLQMDLG", "Bad Bunny"),
    ("25180571abce9472f61bd722", "Fine Line", "Harry Styles"),
    (
        "266c6dd0b0dbf3ef511bb4ee",
        "Magia & Efectos Especiales",
        "Various",
    ),
    ("bb54dde68cd23e2a268ae0f5", "Midnights", "Taylor Swift"),
    (
        "b1c4b76e23414c9f20242268",
        "beerbongs & bentleys",
        "Post Malone",
    ),
    ("8b52c6b9bc4e43d873869699", "DAMN.", "Kendrick Lamar"),
];

/// Size prefixes the Spotify image CDN accepts in front of a cover hash.
pub const COVER_64: &str = "ab67616d00004851";
pub const COVER_300: &str = "ab67616d00001e02";
pub const COVER_640: &str = "ab67616d0000b273";

pub fn cover_url(size_prefix: &str, hash: &str) -> String {
    format!("https://i.scdn.co/image/{size_prefix}{hash}")
}

/// Number of cards on the home page: every album at 300px, then the first
/// ones again at 640px so every card is a distinct URL (a repeated URL would
/// hide whether anything is fetched twice).
pub const CARD_COUNT: usize = 50;

pub struct HomeView {
    cards: Vec<(String, &'static str, &'static str)>,
    pub scroll: ScrollHandle,
}

impl HomeView {
    pub fn new() -> Self {
        let cards = (0..CARD_COUNT)
            .map(|i| {
                let (hash, title, artist) = ALBUMS[i % ALBUMS.len()];
                let size = if i < ALBUMS.len() {
                    COVER_300
                } else {
                    COVER_640
                };
                (cover_url(size, hash), title, artist)
            })
            .collect();
        Self {
            cards,
            scroll: ScrollHandle::new(),
        }
    }
}

impl Render for HomeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let cards = self
            .cards
            .iter()
            .enumerate()
            .map(|(i, (url, title, artist))| {
                v_flex()
                    .id(("card", i))
                    .w(px(180.))
                    .p_2()
                    .gap_2()
                    .rounded(px(8.))
                    .hover(|s| s.bg(rgb(0x1f1f1f)))
                    .child(
                        img(url.clone())
                            .size(px(164.))
                            .rounded(px(6.))
                            .object_fit(ObjectFit::Cover)
                            // Shown until the bytes arrive and are decoded.
                            .with_loading(|| div().size_full().bg(rgb(0x2a2a2a)).into_any_element())
                            .with_fallback(|| {
                                div().size_full().bg(rgb(0x3a1a1a)).into_any_element()
                            }),
                    )
                    .child(div().text_sm().truncate().child(*title))
                    .child(div().text_xs().text_color(muted).truncate().child(*artist))
            });

        v_flex()
            .id("home-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p_6()
            .gap_4()
            .child(
                div()
                    .text_3xl()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child("Good evening"),
            )
            .child(h_flex().flex_wrap().gap_2().children(cards))
    }
}
