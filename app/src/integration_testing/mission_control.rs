use warpui::integration::AssertionCallback;
use warpui::{SingletonEntity, async_assert, async_assert_eq};

use crate::integration_testing::view_getters::workspace_view;
use crate::mission_control::MissionControlModel;

/// The saved position of the button that opens Mission Control.
pub const MISSION_CONTROL_BUTTON_POSITION_ID: &str = "workspace:mission_control_button";

/// Asserts how many terminals the Mission Control button says need the user.
pub fn assert_needs_you_count(expected: usize) -> AssertionCallback {
    Box::new(move |app, _| {
        let count = MissionControlModel::handle(app).read(app, |model, _| model.needs_you_count());
        async_assert_eq!(count, expected)
    })
}

pub fn assert_mission_control_open(expected: bool) -> AssertionCallback {
    Box::new(move |app, window_id| {
        let is_open = workspace_view(app, window_id)
            .read(app, |workspace, _| workspace.is_mission_control_open());
        async_assert!(
            is_open == expected,
            "expected Mission Control open to be {expected}, but it was {is_open}"
        )
    })
}
