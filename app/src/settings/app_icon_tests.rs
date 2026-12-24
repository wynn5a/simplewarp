use std::path::Path;

use enum_iterator::all;
use serde_json::json;
use settings_value::SettingsValue;

use super::*;

#[test]
fn every_icon_has_an_image() {
    let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("channels/stable/icon/alternate");
    for icon in all::<AppIcon>() {
        let file_name = AppIconSettings::get_base_icon_file_name(icon);
        assert!(
            resources.join(format!("{file_name}.png")).is_file(),
            "{icon} has no image"
        );
    }
}

#[test]
fn icons_are_read_from_the_settings_file_by_name() {
    assert_eq!(
        AppIcon::from_file_value(&json!("molten")),
        Some(AppIcon::Molten)
    );
    assert_eq!(AppIcon::from_file_value(&json!("aurora")), None);
}
