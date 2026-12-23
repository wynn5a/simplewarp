use enum_iterator::Sequence;
use serde::{Deserialize, Serialize};
use warp_core::settings::SupportedPlatforms;
use warp_core::settings::macros::define_settings_group;

/// The app icon to use (mac-only).
///
/// IMPORTANT NOTE: If you add a new icon, you will need to update the logic in WarpDockTilePlugin.m
/// to read the new icon and also add the icon to app/DockTilePlugin/Resources.
#[derive(
    Default,
    Debug,
    Clone,
    Copy,
    PartialEq,
    Serialize,
    Deserialize,
    Sequence,
    schemars::JsonSchema,
    settings_value::SettingsValue,
)]
#[schemars(
    description = "The app icon displayed in the dock.",
    rename_all = "snake_case"
)]
pub enum AppIcon {
    /// White and rust-orange SimpleWarp mark on a dark iron tile.
    #[default]
    #[schemars(description = "Default")]
    Default,
    #[schemars(description = "Paper")]
    Paper,
    #[schemars(description = "Ink")]
    Ink,
    #[schemars(description = "Verdigris")]
    Verdigris,
    #[schemars(description = "Phosphor")]
    Phosphor,
    #[schemars(description = "Molten")]
    Molten,
}

impl std::fmt::Display for AppIcon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = match &self {
            AppIcon::Default => "Default",
            AppIcon::Paper => "Paper",
            AppIcon::Ink => "Ink",
            AppIcon::Verdigris => "Verdigris",
            AppIcon::Phosphor => "Phosphor",
            AppIcon::Molten => "Molten",
        };
        write!(f, "{value}")
    }
}

impl AppIconSettings {
    pub fn get_base_icon_file_name(icon: AppIcon) -> &'static str {
        match icon {
            AppIcon::Default => "warp_2",
            AppIcon::Paper => "paper",
            AppIcon::Ink => "ink",
            AppIcon::Verdigris => "verdigris",
            AppIcon::Phosphor => "phosphor",
            AppIcon::Molten => "molten",
        }
    }
}

define_settings_group!(AppIconSettings, settings: [
    app_icon: AppIconState {
        type: AppIcon,
        default: AppIcon::Default,
        supported_platforms: SupportedPlatforms::MAC,
        surface: settings::SettingSurfaces::GUI,
        private: false,
        storage_key: "AppIcon",
        toml_path: "appearance.icon.app_icon",
        description: "The app icon displayed in the dock.",
    },
    show_dock_icon: ShowDockIconState {
        type: bool,
        default: true,
        supported_platforms: SupportedPlatforms::MAC,
        surface: settings::SettingSurfaces::GUI,
        private: false,
        storage_key: "ShowDockIcon",
        toml_path: "appearance.icon.show_dock_icon",
        description: "Whether SimpleWarp is shown in the macOS Dock and Cmd-Tab switcher.",
    },
]);

#[cfg(test)]
#[path = "app_icon_tests.rs"]
mod tests;
