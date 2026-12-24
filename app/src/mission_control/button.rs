use warp_core::ui::theme::color::internal_colors;
use warpui::elements::{
    Align, ConstrainedBox, Container, CornerRadius, CrossAxisAlignment, Element, Flex,
    MouseStateHandle, ParentElement, Radius, SavePosition, Text,
};
use warpui::fonts::{Properties, Weight};
use warpui::ui_components::button::Button;
use warpui::ui_components::components::{Coords, UiComponent, UiComponentStyles};
use warpui::{AppContext, SingletonEntity};

use super::{Card, CardState, MissionControlModel};
use crate::appearance::Appearance;
use crate::ui_components::icons::Icon;
use crate::util::bindings::keybinding_name_to_display_string;
use crate::workspace::WorkspaceAction;

const POSITION_ID: &str = "workspace:mission_control_button";
const TOGGLE_BINDING_NAME: &str = "workspace:toggle_mission_control";

const ICON_SIZE: f32 = 16.;
const BADGE_HEIGHT: f32 = 14.;
const BADGE_FONT_SIZE: f32 = 10.;
const MAX_BADGE_COUNT: usize = 99;

/// The top bar button that opens and closes Mission Control.
pub(crate) fn render_mission_control_button(
    mouse_state: MouseStateHandle,
    is_open: bool,
    appearance: &Appearance,
    app: &AppContext,
) -> Box<dyn Element> {
    let theme = appearance.theme();
    let model = MissionControlModel::as_ref(app);

    let font_color = if is_open {
        theme.main_text_color(theme.background())
    } else {
        theme.sub_text_color(theme.background())
    };

    let mut label = Flex::row()
        .with_cross_axis_alignment(CrossAxisAlignment::Center)
        .with_child(
            ConstrainedBox::new(Icon::Grid.to_warpui_icon(font_color).finish())
                .with_width(ICON_SIZE)
                .with_height(ICON_SIZE)
                .finish(),
        );
    if let Some(text) = badge_text(model.needs_you_count()) {
        label.add_child(
            Container::new(render_badge(text, appearance))
                .with_margin_left(4.)
                .finish(),
        );
    }

    let default_styles = UiComponentStyles {
        font_color: Some(font_color.into()),
        font_size: Some(12.),
        font_weight: Some(Weight::Medium),
        font_family_id: Some(appearance.ui_font_family()),
        height: Some(24.),
        border_radius: Some(CornerRadius::with_all(Radius::Pixels(4.))),
        border_width: Some(0.),
        padding: Some(Coords {
            top: 0.,
            bottom: 0.,
            left: 4.,
            right: 4.,
        }),
        ..Default::default()
    };
    let hover_styles = UiComponentStyles {
        background: Some(theme.surface_2().into()),
        ..default_styles
    };
    let clicked_styles = UiComponentStyles {
        background: Some(theme.background().into()),
        ..default_styles
    };

    let mut button = Button::new(
        mouse_state,
        default_styles,
        Some(hover_styles),
        Some(clicked_styles),
        None,
    )
    .with_custom_label(label.finish());
    if is_open {
        button = button.active().with_active_styles(UiComponentStyles {
            background: Some(internal_colors::fg_overlay_3(theme).into()),
            ..Default::default()
        });
    }

    let ui_builder = appearance.ui_builder().clone();
    let tooltip = tooltip_text(model.cards());
    let shortcut = keybinding_name_to_display_string(TOGGLE_BINDING_NAME, app);
    let hoverable = button
        .with_tooltip(move || match shortcut {
            Some(shortcut) => ui_builder
                .tool_tip_with_sublabel(tooltip, shortcut)
                .build()
                .finish(),
            None => ui_builder.tool_tip(tooltip).build().finish(),
        })
        .build()
        .on_click(|ctx, _, _| ctx.dispatch_typed_action(WorkspaceAction::ToggleMissionControl));

    SavePosition::new(Align::new(hoverable.finish()).finish(), POSITION_ID).finish()
}

fn render_badge(text: String, appearance: &Appearance) -> Box<dyn Element> {
    let theme = appearance.theme();
    let background = theme.ansi_fg_yellow();
    // `Align` would fill the bar's width, so the pill gets its height from its padding instead.
    let line_height_ratio = 1.2;
    let vertical_padding = (BADGE_HEIGHT - BADGE_FONT_SIZE * line_height_ratio) / 2.;
    Container::new(
        Text::new_inline(text, appearance.ui_font_family(), BADGE_FONT_SIZE)
            .with_line_height_ratio(line_height_ratio)
            .with_color(theme.font_color(background).into())
            .with_style(Properties::default().weight(Weight::Semibold))
            .with_selectable(false)
            .finish(),
    )
    .with_horizontal_padding(4.)
    .with_vertical_padding(vertical_padding)
    .with_background(background)
    .with_corner_radius(CornerRadius::with_all(Radius::Pixels(BADGE_HEIGHT / 2.)))
    .finish()
}

/// The text of the badge, or `None` when nothing needs the user.
pub(super) fn badge_text(count: usize) -> Option<String> {
    if count == 0 {
        None
    } else if count > MAX_BADGE_COUNT {
        Some(format!("{MAX_BADGE_COUNT}+"))
    } else {
        Some(count.to_string())
    }
}

/// Names the page and says how many cards each column holds, leaving out empty columns.
pub(super) fn tooltip_text(cards: &[Card]) -> String {
    let (mut needs_you, mut working, mut finished) = (0, 0, 0);
    for card in cards {
        match card.state {
            CardState::Blocked | CardState::Failed => needs_you += 1,
            CardState::Working => working += 1,
            CardState::Finished => finished += 1,
        }
    }
    let counts = [
        (
            needs_you,
            if needs_you == 1 {
                "needs you"
            } else {
                "need you"
            },
        ),
        (working, "working"),
        (finished, "finished"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, label)| format!("{count} {label}"))
    .collect::<Vec<_>>();

    if counts.is_empty() {
        "Mission Control".to_string()
    } else {
        format!("Mission Control: {}", counts.join(", "))
    }
}
