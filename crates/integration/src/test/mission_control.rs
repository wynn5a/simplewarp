use std::time::Duration;

use warp::cmd_or_ctrl_shift;
use warp::integration_testing::mission_control::{
    MISSION_CONTROL_BUTTON_POSITION_ID, assert_mission_control_open, assert_needs_you_count,
};
use warp::integration_testing::terminal::{
    assert_single_terminal_in_tab_bootstrapped, execute_long_running_command,
    wait_until_bootstrapped_single_pane_for_tab,
};
use warp::integration_testing::workspace::{assert_focused_tab_index, assert_tab_count};
use warpui_core::integration::TestStep;

use super::new_builder;
use crate::Builder;

fn open_tab(tab_index: usize) -> TestStep {
    TestStep::new("Open another tab")
        .with_keystrokes(&[cmd_or_ctrl_shift("t")])
        .set_timeout(Duration::from_secs(20))
        .add_assertion(move |app, window_id| {
            assert_single_terminal_in_tab_bootstrapped(app, window_id, tab_index)
        })
        .add_assertion(assert_tab_count(tab_index + 1))
}

/// A program in a background tab that waits for the user shows up on the Mission Control button,
/// and its card leads back to that tab.
pub fn test_mission_control_opens_the_tab_that_needs_you() -> Builder {
    new_builder()
        .with_step(wait_until_bootstrapped_single_pane_for_tab(0))
        .with_step(execute_long_running_command(
            0,
            r"printf '\033]7501;state=blocked:kind=permission:app=deploy\033\\'; sleep 100"
                .to_owned(),
        ))
        .with_step(open_tab(1))
        .with_step(
            TestStep::new("The button counts the waiting program")
                .add_assertion(assert_needs_you_count(1))
                .add_assertion(assert_focused_tab_index(1)),
        )
        .with_step(
            TestStep::new("Open Mission Control from the button")
                .with_click_on_saved_position(MISSION_CONTROL_BUTTON_POSITION_ID)
                .add_assertion(assert_mission_control_open(true)),
        )
        .with_step(
            TestStep::new("Escape returns to the tab that was active")
                .with_keystrokes(&["escape"])
                .add_assertion(assert_mission_control_open(false))
                .add_assertion(assert_focused_tab_index(1)),
        )
        .with_step(
            TestStep::new("Reopen with the shortcut")
                .with_keystrokes(&["cmdorctrl-shift-U"])
                .add_assertion(assert_mission_control_open(true)),
        )
        .with_step(
            TestStep::new("Open the waiting program's tab from its card")
                .with_keystrokes(&["down", "enter"])
                .add_assertion(assert_mission_control_open(false))
                .add_assertion(assert_focused_tab_index(0)),
        )
}
