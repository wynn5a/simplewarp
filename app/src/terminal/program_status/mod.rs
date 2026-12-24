//! Program status reported by programs through the OSC 7501 escape sequence.

pub mod protocol;
mod store;

use std::collections::HashMap;

use warpui::{Entity, EntityId, ModelContext, SingletonEntity};

pub use self::protocol::{BlockedKind, ProgramState, ProgramStatusReport};
use self::store::ProgramStatusStore;
pub use self::store::{ProgramStatusRecord, ReportSource};

pub enum ProgramStatusModelEvent {
    Changed { terminal_view_id: EntityId },
}

/// Tracks the program status records of every terminal view. All mutations happen on the UI
/// thread, driven by events from the terminal model.
#[derive(Default)]
pub struct ProgramStatusModel {
    stores: HashMap<EntityId, ProgramStatusStore>,
}

impl Entity for ProgramStatusModel {
    type Event = ProgramStatusModelEvent;
}

impl SingletonEntity for ProgramStatusModel {}

impl ProgramStatusModel {
    pub fn new() -> Self {
        Self::default()
    }

    /// The root record of the terminal, which is what tab and pane indicators show.
    pub fn status(&self, terminal_view_id: EntityId) -> Option<&ProgramStatusRecord> {
        self.stores.get(&terminal_view_id)?.root()
    }

    /// Like [`Self::status`], but `None` while the terminal has only shown progress through the
    /// OSC 9;4 bridge, which any build tool may do.
    pub fn self_reported_status(&self, terminal_view_id: EntityId) -> Option<&ProgramStatusRecord> {
        let store = self.stores.get(&terminal_view_id)?;
        store
            .has_seen_program_status()
            .then(|| store.root())
            .flatten()
    }

    pub fn apply_report(
        &mut self,
        terminal_view_id: EntityId,
        report: ProgramStatusReport,
        source: ReportSource,
        ctx: &mut ModelContext<Self>,
    ) {
        let store = self.stores.entry(terminal_view_id).or_default();
        let changed = store.apply(report, source);
        Self::finish_update(terminal_view_id, changed, ctx);
    }

    /// Drops `working`/`blocked` records: the process that reported them is gone.
    pub fn drop_running(&mut self, terminal_view_id: EntityId, ctx: &mut ModelContext<Self>) {
        self.update_existing(terminal_view_id, ProgramStatusStore::drop_running, ctx);
    }

    /// Drops `done`/`error` records, which stay visible until the user interacts.
    pub fn drop_finished(&mut self, terminal_view_id: EntityId, ctx: &mut ModelContext<Self>) {
        self.update_existing(terminal_view_id, ProgramStatusStore::drop_finished, ctx);
    }

    pub fn reset(&mut self, terminal_view_id: EntityId, ctx: &mut ModelContext<Self>) {
        self.update_existing(terminal_view_id, ProgramStatusStore::reset, ctx);
    }

    pub fn remove_terminal(&mut self, terminal_view_id: EntityId, ctx: &mut ModelContext<Self>) {
        if self.stores.remove(&terminal_view_id).is_some() {
            ctx.emit(ProgramStatusModelEvent::Changed { terminal_view_id });
        }
    }

    fn update_existing(
        &mut self,
        terminal_view_id: EntityId,
        update: impl FnOnce(&mut ProgramStatusStore) -> bool,
        ctx: &mut ModelContext<Self>,
    ) {
        let changed = self.stores.get_mut(&terminal_view_id).is_some_and(update);
        Self::finish_update(terminal_view_id, changed, ctx);
    }

    fn finish_update(terminal_view_id: EntityId, changed: bool, ctx: &mut ModelContext<Self>) {
        if changed {
            ctx.emit(ProgramStatusModelEvent::Changed { terminal_view_id });
        }
    }
}

/// What a root record asks of the user, independent of which program reported it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramAttention {
    NeedsInput(Option<BlockedKind>),
    Finished { success: bool },
}

impl ProgramAttention {
    fn of(record: &ProgramStatusRecord) -> Option<Self> {
        match record.state {
            ProgramState::Blocked => Some(Self::NeedsInput(record.kind)),
            ProgramState::Done => Some(Self::Finished { success: true }),
            ProgramState::Error => Some(Self::Finished { success: false }),
            ProgramState::Idle | ProgramState::Working => None,
        }
    }

    /// The attention `next` newly asks for, compared with `previous`. Repeated reports of the same
    /// state (a program refreshing its `msg`, say) ask for nothing new.
    pub fn newly_raised(
        previous: Option<&ProgramStatusRecord>,
        next: &ProgramStatusRecord,
    ) -> Option<Self> {
        let attention = Self::of(next)?;
        (previous.and_then(Self::of) != Some(attention)).then_some(attention)
    }
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
