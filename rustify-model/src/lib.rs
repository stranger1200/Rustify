//! Rustify's data model: tracks, albums, artists, playlists, shows, search
//! results and the persisted `Config`, shared by the druid UI (rustify-gui)
//! and the GPUI UI (rustify-app).
//!
//! Nothing here depends on a UI toolkit. The `druid` feature adds druid's
//! `Data` and `Lens` impls, which rustify-gui needs.
