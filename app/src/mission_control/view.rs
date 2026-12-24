use std::collections::HashMap;
use std::time::Duration;

use warpui::accessibility::{AccessibilityContent, WarpA11yRole};
use warpui::r#async::{SpawnedFutureHandle, Timer};
use warpui::elements::new_scrollable::{NewScrollable, ScrollableAppearance, SingleAxisConfig};
use warpui::elements::{
    Align, ChildView, ClippedScrollStateHandle, ConstrainedBox, Container, CrossAxisAlignment,
    Element, Expanded, Fill as ElementFill, Flex, FormattedTextElement, MainAxisAlignment,
    MainAxisSize, ParentElement, ScrollTarget, ScrollToPositionMode, ScrollbarWidth, Shrinkable,
    SizeConstraintCondition, SizeConstraintSwitch, Text,
};
use warpui::fonts::{Properties, Weight};
use warpui::keymap::{FixedBinding, Keystroke};
use warpui::text_layout::TextAlignment;
use warpui::{
    AppContext, Entity, EntityId, SingletonEntity, TypedActionView, View, ViewContext, ViewHandle,
};

use super::card_view::{CardButton, CardUi, accessible_text, card_position_id};
use super::{Card, CardState, MissionControlEvent, MissionControlModel};
use crate::appearance::Appearance;
use crate::ui_components::icons::Icon;
use crate::view_components::action_button::{
    ActionButton, ButtonSize, KeystrokeSource, SecondaryTheme,
};
use crate::workspace::WorkspaceAction;

/// How often card ages are redrawn. They are shown in minutes.
const AGE_REFRESH_INTERVAL: Duration = Duration::from_secs(15);

/// Below this page width the columns are stacked into one.
const STACKED_MAX_WIDTH: f32 = 840.;

/// Matches the title of a settings page.
const TITLE_FONT_SIZE: f32 = 23.;
const PAGE_PADDING: f32 = 32.;
const PAGE_VERTICAL_PADDING: f32 = 24.;
const COLUMN_SPACING: f32 = 24.;
const CARD_SPACING: f32 = 12.;
const STACKED_COLUMN_SPACING: f32 = 32.;
/// Room to the right of the cards, so that a scrollbar never covers them.
const SCROLLBAR_GUTTER: f32 = 12.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Column {
    NeedsYou,
    Working,
    Finished,
}

impl Column {
    const ALL: [Self; 3] = [Self::NeedsYou, Self::Working, Self::Finished];

    pub(super) fn of(state: CardState) -> Self {
        match state {
            CardState::Blocked | CardState::Failed => Self::NeedsYou,
            CardState::Working => Self::Working,
            CardState::Finished => Self::Finished,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Working => "Working",
            Self::Finished => "Finished",
        }
    }

    fn empty_text(self) -> &'static str {
        match self {
            Self::NeedsYou => "Nothing needs you right now",
            Self::Working => "Nothing is running",
            Self::Finished => "Nothing has finished yet",
        }
    }

    fn cards(self, cards: &[Card]) -> impl Iterator<Item = &Card> {
        cards
            .iter()
            .filter(move |card| Self::of(card.state) == self)
    }
}

#[derive(Default)]
struct ScrollState {
    needs_you: ClippedScrollStateHandle,
    working: ClippedScrollStateHandle,
    finished: ClippedScrollStateHandle,
    stacked: ClippedScrollStateHandle,
}

impl ScrollState {
    fn column(&self, column: Column) -> &ClippedScrollStateHandle {
        match column {
            Column::NeedsYou => &self.needs_you,
            Column::Working => &self.working,
            Column::Finished => &self.finished,
        }
    }
}

/// The page that lists every card and lets the user act on them.
pub struct MissionControlView {
    /// The card marked with an accent border: the one the page was opened for, or the one the
    /// arrow keys moved to.
    selected: Option<EntityId>,
    card_uis: HashMap<EntityId, CardUi>,
    scroll: ScrollState,
    close_button: ViewHandle<ActionButton>,
    age_timer: Option<SpawnedFutureHandle>,
}

#[derive(Clone, Debug)]
pub enum MissionControlViewAction {
    Close,
    SelectPrevious,
    SelectNext,
    OpenSelected,
    Press {
        terminal_view_id: EntityId,
        button: CardButton,
    },
}

/// Registers the page's fixed keys. Approving has none on purpose.
pub fn init(app: &mut AppContext) {
    use warpui::keymap::macros::*;

    let context = || id!(MissionControlView::ui_name());
    app.register_fixed_bindings([
        FixedBinding::new("escape", MissionControlViewAction::Close, context()),
        FixedBinding::new("up", MissionControlViewAction::SelectPrevious, context()),
        FixedBinding::new("down", MissionControlViewAction::SelectNext, context()),
        FixedBinding::new("enter", MissionControlViewAction::OpenSelected, context()),
        FixedBinding::new(
            "numpadenter",
            MissionControlViewAction::OpenSelected,
            context(),
        ),
    ]);
}

impl MissionControlView {
    pub fn new(ctx: &mut ViewContext<Self>) -> Self {
        let close_button = ctx.add_typed_action_view(|ctx| {
            ActionButton::new("Close", SecondaryTheme)
                .with_size(ButtonSize::Small)
                .with_keybinding(
                    KeystrokeSource::Fixed(Keystroke {
                        key: "escape".to_string(),
                        ..Default::default()
                    }),
                    ctx,
                )
                .on_click(|ctx| ctx.dispatch_typed_action(MissionControlViewAction::Close))
        });
        ctx.subscribe_to_model(
            &MissionControlModel::handle(ctx),
            |me, _, event, ctx| match event {
                MissionControlEvent::Changed => me.sync_cards(ctx),
            },
        );

        let mut me = Self {
            selected: None,
            card_uis: HashMap::new(),
            scroll: Default::default(),
            close_button,
            age_timer: None,
        };
        me.sync_cards(ctx);
        me
    }

    /// Prepares the page for being shown, scrolling to and marking the card of `highlighted`.
    pub fn on_open(&mut self, highlighted: Option<EntityId>, ctx: &mut ViewContext<Self>) {
        self.selected = None;
        self.scroll = Default::default();
        if let Some(terminal_view_id) = highlighted {
            self.select(terminal_view_id, ctx);
        }
        self.schedule_age_refresh(ctx);
        ctx.focus_self();
        ctx.notify();
    }

    /// Stops the page's background work while it is hidden.
    pub fn on_close(&mut self, _: &mut ViewContext<Self>) {
        self.selected = None;
        if let Some(timer) = self.age_timer.take() {
            timer.abort();
        }
    }

    fn schedule_age_refresh(&mut self, ctx: &mut ViewContext<Self>) {
        if let Some(timer) = self.age_timer.take() {
            timer.abort();
        }
        self.age_timer = Some(ctx.spawn_abortable(
            Timer::after(AGE_REFRESH_INTERVAL),
            |me, _, ctx| {
                me.schedule_age_refresh(ctx);
                ctx.notify();
            },
            |_, _| {},
        ));
    }

    fn sync_cards(&mut self, ctx: &mut ViewContext<Self>) {
        let cards = MissionControlModel::as_ref(ctx).cards().to_vec();
        self.card_uis
            .retain(|id, _| cards.iter().any(|card| card.terminal_view_id == *id));
        for card in &cards {
            match self.card_uis.get_mut(&card.terminal_view_id) {
                Some(card_ui) => card_ui.update(card, ctx),
                None => {
                    let card_ui = CardUi::new(card, ctx);
                    self.card_uis.insert(card.terminal_view_id, card_ui);
                }
            }
        }
        self.selected = self.selected.filter(|id| self.card_uis.contains_key(id));
        ctx.notify();
    }

    /// Marks a card and scrolls to it. Does nothing if the terminal has no card.
    fn select(&mut self, terminal_view_id: EntityId, ctx: &mut ViewContext<Self>) {
        let Some((column, content)) = MissionControlModel::as_ref(ctx)
            .cards()
            .iter()
            .find(|card| card.terminal_view_id == terminal_view_id)
            .map(|card| {
                let content = AccessibilityContent::new_without_help(
                    accessible_text(card),
                    WarpA11yRole::MenuItemRole,
                );
                (Column::of(card.state), content)
            })
        else {
            return;
        };

        self.selected = Some(terminal_view_id);
        // Only the layout that fits the window consumes its target.
        for scroll in [self.scroll.column(column), &self.scroll.stacked] {
            scroll.scroll_to_position(ScrollTarget {
                position_id: card_position_id(terminal_view_id),
                mode: ScrollToPositionMode::TopIntoView,
            });
        }
        ctx.emit_a11y_content(content);
        ctx.notify();
    }

    fn move_selection(&mut self, step: Step, ctx: &mut ViewContext<Self>) {
        let ids = display_order(MissionControlModel::as_ref(ctx).cards());
        if let Some(id) = next_selection(&ids, self.selected, step) {
            self.select(id, ctx);
        }
    }

    fn press(
        &mut self,
        terminal_view_id: EntityId,
        button: &CardButton,
        ctx: &mut ViewContext<Self>,
    ) {
        self.selected = None;
        ctx.notify();

        let action = match button {
            CardButton::Approve(approval) => WorkspaceAction::ApproveAgentAction {
                terminal_view_id,
                approval: approval.clone(),
            },
            CardButton::Deny(approval) => WorkspaceAction::DenyAgentAction {
                terminal_view_id,
                approval: approval.clone(),
            },
            CardButton::Retry(conversation_id) => WorkspaceAction::RetryAgentConversation {
                terminal_view_id,
                conversation_id: *conversation_id,
            },
            CardButton::OpenTab => {
                WorkspaceAction::FocusTerminalViewInWorkspace { terminal_view_id }
            }
            CardButton::Clear => {
                MissionControlModel::handle(ctx).update(ctx, |model, ctx| {
                    model.dismiss_finished(terminal_view_id, ctx);
                });
                return;
            }
        };
        // The workspace may call back into this view, which is still being updated.
        ctx.dispatch_typed_action_deferred(action);
    }

    fn render_header(&self, appearance: &Appearance) -> Box<dyn Element> {
        let theme = appearance.theme();
        Flex::row()
            .with_main_axis_size(MainAxisSize::Max)
            .with_main_axis_alignment(MainAxisAlignment::SpaceBetween)
            .with_cross_axis_alignment(CrossAxisAlignment::Center)
            .with_child(
                Shrinkable::new(
                    1.,
                    Text::new_inline(
                        "Mission Control",
                        appearance.ui_font_family(),
                        TITLE_FONT_SIZE,
                    )
                    .with_style(Properties::default().weight(Weight::Bold))
                    .with_color(theme.active_ui_text_color().into())
                    .with_selectable(false)
                    .finish(),
                )
                .finish(),
            )
            .with_child(ChildView::new(&self.close_button).finish())
            .finish()
    }

    fn render_column_heading(
        &self,
        column: Column,
        count: usize,
        appearance: &Appearance,
    ) -> Box<dyn Element> {
        let theme = appearance.theme();
        let text = |text: String| {
            Text::new_inline(text, appearance.ui_font_family(), 14.).with_selectable(false)
        };
        Flex::row()
            .with_spacing(8.)
            .with_child(
                text(column.title().to_string())
                    .with_style(Properties::default().weight(Weight::Semibold))
                    .with_color(theme.main_text_color(theme.background()).into())
                    .finish(),
            )
            .with_child(
                text(count.to_string())
                    .with_color(theme.sub_text_color(theme.background()).into())
                    .finish(),
            )
            .finish()
    }

    fn render_column_cards(
        &self,
        column: Column,
        cards: &[Card],
        appearance: &Appearance,
    ) -> Box<dyn Element> {
        let theme = appearance.theme();
        let mut list = Flex::column()
            .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_spacing(CARD_SPACING);
        let mut is_empty = true;
        for card in column.cards(cards) {
            if let Some(card_ui) = self.card_uis.get(&card.terminal_view_id) {
                let is_selected = self.selected == Some(card.terminal_view_id);
                list.add_child(card_ui.render(card, is_selected, appearance));
                is_empty = false;
            }
        }
        if is_empty {
            list.add_child(
                Text::new(column.empty_text(), appearance.ui_font_family(), 12.)
                    .with_color(theme.disabled_text_color(theme.background()).into())
                    .with_selectable(false)
                    .finish(),
            );
        }
        list.finish()
    }

    fn render_columns(&self, cards: &[Card], appearance: &Appearance) -> Box<dyn Element> {
        let mut row = Flex::row()
            .with_main_axis_size(MainAxisSize::Max)
            .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_spacing(COLUMN_SPACING - SCROLLBAR_GUTTER);
        for column in Column::ALL {
            let count = column.cards(cards).count();
            let list = render_scrollable(
                self.scroll.column(column),
                self.render_column_cards(column, cards, appearance),
                appearance,
            );
            row.add_child(
                Expanded::new(
                    1.,
                    Flex::column()
                        .with_main_axis_size(MainAxisSize::Max)
                        .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
                        .with_spacing(CARD_SPACING)
                        .with_child(self.render_column_heading(column, count, appearance))
                        .with_child(Shrinkable::new(1., list).finish())
                        .finish(),
                )
                .finish(),
            );
        }
        row.finish()
    }

    fn render_stacked(&self, cards: &[Card], appearance: &Appearance) -> Box<dyn Element> {
        let mut sections = Flex::column()
            .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_spacing(STACKED_COLUMN_SPACING);
        for column in Column::ALL {
            let count = column.cards(cards).count();
            sections.add_child(
                Flex::column()
                    .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
                    .with_spacing(CARD_SPACING)
                    .with_child(self.render_column_heading(column, count, appearance))
                    .with_child(self.render_column_cards(column, cards, appearance))
                    .finish(),
            );
        }
        render_scrollable(&self.scroll.stacked, sections.finish(), appearance)
    }
}

fn render_scrollable(
    state: &ClippedScrollStateHandle,
    content: Box<dyn Element>,
    appearance: &Appearance,
) -> Box<dyn Element> {
    let theme = appearance.theme();
    NewScrollable::vertical(
        SingleAxisConfig::Clipped {
            handle: state.clone(),
            child: Container::new(content)
                .with_padding_right(SCROLLBAR_GUTTER)
                .with_padding_bottom(PAGE_VERTICAL_PADDING)
                .finish(),
        },
        theme.nonactive_ui_detail().into(),
        theme.active_ui_detail().into(),
        ElementFill::None,
    )
    .with_vertical_scrollbar(ScrollableAppearance::new(ScrollbarWidth::Auto, true))
    // A command inside a card scrolls before the page does.
    .with_always_handle_events_first(false)
    .finish()
}

fn render_empty_state(appearance: &Appearance) -> Box<dyn Element> {
    let theme = appearance.theme();
    let sub_text = theme.sub_text_color(theme.background());
    let content = Flex::column()
        .with_cross_axis_alignment(CrossAxisAlignment::Center)
        .with_spacing(12.)
        .with_child(
            ConstrainedBox::new(Icon::Grid.to_warpui_icon(sub_text).finish())
                .with_width(24.)
                .with_height(24.)
                .finish(),
        )
        .with_child(
            Text::new_inline("No agents running", appearance.ui_font_family(), 14.)
                .with_style(Properties::default().weight(Weight::Semibold))
                .with_color(sub_text.into())
                .with_selectable(false)
                .finish(),
        )
        .with_child(
            ConstrainedBox::new(
                FormattedTextElement::from_str(
                    "Agents from every window show up here when they are working, need you, or \
                     have finished.",
                    appearance.ui_font_family(),
                    14.,
                )
                .with_alignment(TextAlignment::Center)
                .with_color(theme.disabled_ui_text_color().into_solid())
                .finish(),
            )
            .with_max_width(300.)
            .finish(),
        )
        .finish();
    Align::new(content).finish()
}

#[derive(Clone, Copy)]
pub(super) enum Step {
    Previous,
    Next,
}

/// The cards from the top of the first column to the bottom of the last.
pub(super) fn display_order(cards: &[Card]) -> Vec<EntityId> {
    Column::ALL
        .into_iter()
        .flat_map(|column| column.cards(cards))
        .map(|card| card.terminal_view_id)
        .collect()
}

/// The card to select after `current`, stopping at either end.
pub(super) fn next_selection(
    ids: &[EntityId],
    current: Option<EntityId>,
    step: Step,
) -> Option<EntityId> {
    let last = ids.len().checked_sub(1)?;
    let index = match (ids.iter().position(|id| Some(*id) == current), step) {
        (Some(index), Step::Previous) => index.saturating_sub(1),
        (Some(index), Step::Next) => (index + 1).min(last),
        (None, Step::Previous) => last,
        (None, Step::Next) => 0,
    };
    Some(ids[index])
}

impl Entity for MissionControlView {
    type Event = ();
}

impl TypedActionView for MissionControlView {
    type Action = MissionControlViewAction;

    fn handle_action(&mut self, action: &Self::Action, ctx: &mut ViewContext<Self>) {
        match action {
            MissionControlViewAction::Close => {
                ctx.dispatch_typed_action_deferred(WorkspaceAction::CloseMissionControl);
            }
            MissionControlViewAction::SelectPrevious => self.move_selection(Step::Previous, ctx),
            MissionControlViewAction::SelectNext => self.move_selection(Step::Next, ctx),
            MissionControlViewAction::OpenSelected => {
                if let Some(terminal_view_id) = self.selected {
                    self.press(terminal_view_id, &CardButton::OpenTab, ctx);
                }
            }
            MissionControlViewAction::Press {
                terminal_view_id,
                button,
            } => self.press(*terminal_view_id, button, ctx),
        }
    }
}

impl View for MissionControlView {
    fn ui_name() -> &'static str {
        "MissionControlView"
    }

    fn accessibility_contents(&self, app: &AppContext) -> Option<AccessibilityContent> {
        let cards = MissionControlModel::as_ref(app).cards();
        let counts = Column::ALL
            .map(|column| format!("{}: {}", column.title(), column.cards(cards).count()))
            .join(", ");
        Some(AccessibilityContent::new(
            format!("Mission Control. {counts}"),
            "Use the up and down arrows to choose a card, enter to open its tab, and escape to \
             close the page.",
            WarpA11yRole::WindowRole,
        ))
    }

    fn render(&self, app: &AppContext) -> Box<dyn Element> {
        let appearance = Appearance::as_ref(app);
        let cards = MissionControlModel::as_ref(app).cards();

        let body = if cards.is_empty() {
            render_empty_state(appearance)
        } else {
            SizeConstraintSwitch::new(
                self.render_columns(cards, appearance),
                vec![(
                    SizeConstraintCondition::WidthLessThan(STACKED_MAX_WIDTH),
                    self.render_stacked(cards, appearance),
                )],
            )
            .finish()
        };

        Container::new(
            Flex::column()
                .with_main_axis_size(MainAxisSize::Max)
                .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
                .with_child(
                    Container::new(self.render_header(appearance))
                        .with_padding_right(PAGE_PADDING)
                        .with_padding_bottom(PAGE_VERTICAL_PADDING)
                        .finish(),
                )
                .with_child(
                    Expanded::new(
                        1.,
                        Container::new(body)
                            .with_padding_right(PAGE_PADDING - SCROLLBAR_GUTTER)
                            .finish(),
                    )
                    .finish(),
                )
                .finish(),
        )
        .with_padding_left(PAGE_PADDING)
        .with_padding_top(PAGE_VERTICAL_PADDING)
        .with_background(appearance.theme().background())
        .finish()
    }
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
