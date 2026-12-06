//! Asset source: gpui-kit's default component icons plus the player-bar icons
//! that are not in that default bundle.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

// `gpui_kit_assets::Assets` embeds only the ~100 icons gpui-component itself
// uses (play, pause, heart are there; skip, shuffle, repeat, volume are not).
// This macro embeds just the listed extra Lucide SVGs.
gpui_kit_assets::icon_assets!(
    ExtraIcons,
    [
        SkipBack,
        SkipForward,
        Shuffle,
        Repeat,
        Volume2,
        VolumeX,
        House,
        Library,
        ListMusic,
        // Player bar and right panel.
        Repeat1,
        MonitorSpeaker
    ]
);

/// The application's asset source, registered with `.with_assets(AppAssets)`.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut paths = gpui_kit_assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
