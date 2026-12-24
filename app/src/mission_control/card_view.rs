use std::time::Duration;

use warp_core::ui::theme::Fill;
use warpui::elements::new_scrollable::{NewScrollable, ScrollableAppearance, SingleAxisConfig};
use warpui::elements::{
    Border, ChildView, ClippedScrollStateHandle, ConstrainedBox, Container, CornerRadius,
    CrossAxisAlignment, Element, Expanded, Fill as ElementFill, Flex, Hoverable, MainAxisSize,
    MouseStateHandle, ParentElement, Radius, SavePosition, ScrollbarWidth, Shrinkable, Text, Wrap,
};
use warpui::fonts::{Properties, Weight};
use warpui::platform::Cursor;
use warpui::text_layout::ClipConfig;
use warpui::{EntityId, ViewContext, ViewHandle};

use super::view::{MissionControlView, MissionControlViewAction};
use super::{Card, CardSource, CardState, PendingApproval};
use crate::ai::agent::conversation::{AIConversationId, ConversationStatus};
use crate::appearance::Appearance;
use crate::ui_components::icon_with_status::{IconWithStatusVariant, render_icon_with_status};
use crate::view_components::action_button::{
    ActionButton, ButtonSize, PrimaryTheme, SecondaryTheme,
};

const CARD_PADDING: f32 = 16.;
const CARD_RADIUS: f32 = 8.;
const SECTION_SPACING: f32 = 12.;
const BUTTON_SPACING: f32 = 8.;

/// Matches the agent icon of a vertical tab.
const ICON_SIZE: f32 = 24.;
const ICON_SPACING: f32 = 10.;

const TITLE_FONT_SIZE: f32 = 14.;
const BODY_FONT_SIZE: f32 = 12.;
const LINE_HEIGHT_RATIO: f32 = 1.4;

const TITLE_MAX_LINES: f32 = 2.;
const MESSAGE_MAX_LINES: f32 = 4.;
const DETAIL_MAX_LINES: f32 = 4.;
const DETAIL_SCROLL_LINES: f32 = 10.;
const DETAIL_PADDING: f32 = 10.;

const NOT_SHOWN_IN_FULL: &str = "The full request does not fit here. Open the tab to review it.";

/// A button on a card, with what it acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardButton {
    Approve(PendingApproval),
    Deny(PendingApproval),
    Retry(AIConversationId),
    OpenTab,
    Clear,
}

impl CardButton {
    fn label(&self) -> &'static str {
        match self {
            Self::Approve(_) => "Approve",
            Self::Deny(_) => "Deny",
            Self::Retry(_) => "Retry",
            Self::OpenTab => "Open tab",
            Self::Clear => "Clear",
        }
    }

    fn view(&self) -> ActionButton {
        match self {
            Self::Approve(_) | Self::Retry(_) => ActionButton::new(self.label(), PrimaryTheme),
            Self::Deny(_) | Self::OpenTab | Self::Clear => {
                ActionButton::new(self.label(), SecondaryTheme)
            }
        }
    }
}

/// The buttons of `card`, in display order.
pub(super) fn card_buttons(card: &Card) -> Vec<CardButton> {
    match card.state {
        CardState::Blocked => {
            let mut buttons = Vec::new();
            if let Some(approval) = &card.approval {
                if approval.can_approve {
                    buttons.push(CardButton::Approve(approval.clone()));
                }
                buttons.push(CardButton::Deny(approval.clone()));
            }
            buttons.push(CardButton::OpenTab);
            buttons
        }
        CardState::Failed => match card.source {
            CardSource::NativeAgent { conversation_id } => {
                vec![CardButton::Retry(conversation_id), CardButton::OpenTab]
            }
            CardSource::CliAgent { .. } | CardSource::Program => vec![CardButton::OpenTab],
        },
        CardState::Working => vec![CardButton::OpenTab],
        CardState::Finished => vec![CardButton::OpenTab, CardButton::Clear],
    }
}

/// How long a card has been in its state, in the largest whole unit.
pub(super) fn age_text(age: Duration) -> String {
    let minutes = age.as_secs() / 60;
    match minutes {
        0 => "<1m".to_string(),
        1..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        1440.. => format!("{}d", minutes / 1440),
    }
}

/// What a screen reader says for a card.
pub(super) fn accessible_text(card: &Card) -> String {
    let status = match card.state {
        CardState::Blocked => "waiting for you",
        CardState::Failed => "failed",
        CardState::Working => "working",
        CardState::Finished => "finished",
    };
    let mut text = format!("{}, {}, {status}", card.title, card.source_name);
    for extra in [&card.message, &card.detail].into_iter().flatten() {
        text.push_str(". ");
        text.push_str(extra);
    }
    text
}

pub(super) fn card_position_id(terminal_view_id: EntityId) -> String {
    format!("mission_control:card_{terminal_view_id}")
}

/// The view state of one card, kept for as long as the card is listed.
pub(super) struct CardUi {
    mouse_state: MouseStateHandle,
    detail_scroll: ClippedScrollStateHandle,
    detail: Option<String>,
    buttons: Vec<(CardButton, ViewHandle<ActionButton>)>,
}

impl CardUi {
    pub(super) fn new(card: &Card, ctx: &mut ViewContext<MissionControlView>) -> Self {
        Self {
            mouse_state: Default::default(),
            detail_scroll: Default::default(),
            detail: card.detail.clone(),
            buttons: create_buttons(card.terminal_view_id, card_buttons(card), ctx),
        }
    }

    /// Replaces the buttons when they would act on something else. A press that began on an old
    /// button is dropped with it, so it cannot approve the action that took its place.
    pub(super) fn update(&mut self, card: &Card, ctx: &mut ViewContext<MissionControlView>) {
        if self.detail != card.detail {
            self.detail = card.detail.clone();
            self.detail_scroll = Default::default();
        }
        let buttons = card_buttons(card);
        if !self.buttons.iter().map(|(button, _)| button).eq(&buttons) {
            self.buttons = create_buttons(card.terminal_view_id, buttons, ctx);
        }
    }

    pub(super) fn render(
        &self,
        card: &Card,
        is_selected: bool,
        appearance: &Appearance,
    ) -> Box<dyn Element> {
        let theme = appearance.theme();
        let terminal_view_id = card.terminal_view_id;
        let border = if is_selected {
            theme.accent()
        } else {
            theme.surface_3()
        };
        let hoverable = Hoverable::new(self.mouse_state.clone(), move |state| {
            let background = if state.is_hovered() {
                theme.surface_2()
            } else {
                theme.surface_1()
            };
            Container::new(self.render_content(card, background, appearance))
                .with_uniform_padding(CARD_PADDING)
                .with_background(background)
                .with_border(Border::all(1.).with_border_fill(border))
                .with_corner_radius(CornerRadius::with_all(Radius::Pixels(CARD_RADIUS)))
                .finish()
        })
        .with_defer_events_to_children()
        .with_cursor(Cursor::PointingHand)
        .on_click(move |ctx, _, _| {
            ctx.dispatch_typed_action(MissionControlViewAction::Press {
                terminal_view_id,
                button: CardButton::OpenTab,
            });
        });

        SavePosition::new(hoverable.finish(), &card_position_id(terminal_view_id)).finish()
    }

    fn render_content(
        &self,
        card: &Card,
        background: Fill,
        appearance: &Appearance,
    ) -> Box<dyn Element> {
        let theme = appearance.theme();
        let main_text = theme.main_text_color(background);
        let sub_text = theme.sub_text_color(background);

        let mut content = Flex::column()
            .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_spacing(SECTION_SPACING)
            .with_child(render_heading(card, background, appearance));

        if let Some(message) = &card.message {
            let color = match card.state {
                CardState::Blocked | CardState::Failed => main_text,
                CardState::Working | CardState::Finished => sub_text,
            };
            let text = body_text(message, color, appearance);
            // What the user is asked to approve is never cut off.
            content.add_child(if card.approval.is_some() {
                text
            } else {
                clamp_lines(text, BODY_FONT_SIZE, MESSAGE_MAX_LINES)
            });
        }
        if let Some(detail) = &card.detail {
            content.add_child(self.render_detail(detail, card.approval.is_some(), appearance));
        }
        if card
            .approval
            .as_ref()
            .is_some_and(|approval| !approval.can_approve)
        {
            content.add_child(body_text(NOT_SHOWN_IN_FULL, sub_text, appearance));
        }

        content.add_child(
            Wrap::row()
                .with_spacing(BUTTON_SPACING)
                .with_run_spacing(BUTTON_SPACING)
                .with_children(
                    self.buttons
                        .iter()
                        .map(|(_, view)| ChildView::new(view).finish()),
                )
                .finish(),
        );
        content.finish()
    }

    fn render_detail(
        &self,
        detail: &str,
        is_scrollable: bool,
        appearance: &Appearance,
    ) -> Box<dyn Element> {
        let theme = appearance.theme();
        let background = theme.background();
        let text = Text::new(
            detail.to_string(),
            appearance.monospace_font_family(),
            BODY_FONT_SIZE,
        )
        .with_line_height_ratio(LINE_HEIGHT_RATIO)
        .with_color(theme.main_text_color(background).into())
        .with_selectable(false)
        .finish();

        let content = if is_scrollable {
            ConstrainedBox::new(
                NewScrollable::vertical(
                    SingleAxisConfig::Clipped {
                        handle: self.detail_scroll.clone(),
                        child: Container::new(text)
                            .with_uniform_padding(DETAIL_PADDING)
                            .finish(),
                    },
                    theme.nonactive_ui_detail().into(),
                    theme.active_ui_detail().into(),
                    ElementFill::None,
                )
                .with_vertical_scrollbar(ScrollableAppearance::new(ScrollbarWidth::Auto, true))
                .with_propagate_mousewheel_if_not_handled(true)
                .finish(),
            )
            .with_max_height(
                DETAIL_SCROLL_LINES * BODY_FONT_SIZE * LINE_HEIGHT_RATIO + 2. * DETAIL_PADDING,
            )
            .finish()
        } else {
            Container::new(clamp_lines(text, BODY_FONT_SIZE, DETAIL_MAX_LINES))
                .with_uniform_padding(DETAIL_PADDING)
                .finish()
        };

        Container::new(content)
            .with_background(background)
            .with_corner_radius(CornerRadius::with_all(Radius::Pixels(6.)))
            .finish()
    }
}

fn create_buttons(
    terminal_view_id: EntityId,
    buttons: Vec<CardButton>,
    ctx: &mut ViewContext<MissionControlView>,
) -> Vec<(CardButton, ViewHandle<ActionButton>)> {
    buttons
        .into_iter()
        .map(|button| {
            let pressed = button.clone();
            let view = ctx.add_typed_action_view(|_| {
                button
                    .view()
                    .with_size(ButtonSize::Small)
                    .on_click(move |ctx| {
                        ctx.dispatch_typed_action(MissionControlViewAction::Press {
                            terminal_view_id,
                            button: pressed.clone(),
                        });
                    })
            });
            (button, view)
        })
        .collect()
}

fn render_heading(card: &Card, background: Fill, appearance: &Appearance) -> Box<dyn Element> {
    let theme = appearance.theme();
    let sub_text = theme.sub_text_color(background);

    let status = Some(match card.state {
        CardState::Blocked => ConversationStatus::Blocked {
            blocked_action: String::new(),
        },
        CardState::Failed => ConversationStatus::Error,
        CardState::Working => ConversationStatus::InProgress,
        CardState::Finished => ConversationStatus::Success,
    });
    let variant = match card.source {
        CardSource::NativeAgent { .. } => IconWithStatusVariant::OzAgent { status },
        CardSource::CliAgent { agent } => IconWithStatusVariant::CLIAgent { agent, status },
        CardSource::Program => IconWithStatusVariant::Program { status },
    };

    let title = clamp_lines(
        Text::new(
            card.title.clone(),
            appearance.ui_font_family(),
            TITLE_FONT_SIZE,
        )
        .with_line_height_ratio(LINE_HEIGHT_RATIO)
        .with_style(Properties::default().weight(Weight::Semibold))
        .with_color(theme.main_text_color(background).into())
        .with_selectable(false)
        .finish(),
        TITLE_FONT_SIZE,
        TITLE_MAX_LINES,
    );
    let meta_text = |text: String| {
        Text::new_inline(text, appearance.ui_font_family(), BODY_FONT_SIZE)
            .with_line_height_ratio(LINE_HEIGHT_RATIO)
            .with_color(sub_text.into())
            .with_selectable(false)
    };
    let meta = Flex::row()
        .with_child(
            Shrinkable::new(
                1.,
                meta_text(card.source_name.clone())
                    .with_clip(ClipConfig::ellipsis())
                    .finish(),
            )
            .finish(),
        )
        .with_child(meta_text(format!(" · {}", age_text(card.since.elapsed()))).finish())
        .finish();

    Flex::row()
        .with_main_axis_size(MainAxisSize::Max)
        .with_cross_axis_alignment(CrossAxisAlignment::Start)
        .with_spacing(ICON_SPACING)
        .with_child(render_icon_with_status(
            variant, ICON_SIZE, 0., theme, background,
        ))
        .with_child(
            Expanded::new(
                1.,
                Flex::column()
                    .with_cross_axis_alignment(CrossAxisAlignment::Start)
                    .with_spacing(2.)
                    .with_child(title)
                    .with_child(meta)
                    .finish(),
            )
            .finish(),
        )
        .finish()
}

fn body_text(text: &str, color: Fill, appearance: &Appearance) -> Box<dyn Element> {
    Text::new(
        text.to_string(),
        appearance.ui_font_family(),
        BODY_FONT_SIZE,
    )
    .with_line_height_ratio(LINE_HEIGHT_RATIO)
    .with_color(color.into())
    .with_selectable(false)
    .finish()
}

fn clamp_lines(text: Box<dyn Element>, font_size: f32, lines: f32) -> Box<dyn Element> {
    ConstrainedBox::new(text)
        .with_max_height(lines * font_size * LINE_HEIGHT_RATIO)
        .finish()
}
