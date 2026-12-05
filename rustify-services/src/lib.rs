//! Rustify's services that don't depend on a UI toolkit, shared by
//! rustify-gui and the GPUI UI (rustify-app): the Spotify Web API client and
//! the web player.

#![allow(clippy::new_without_default, clippy::type_complexity)]

pub mod webapi;
pub mod webplayer;
