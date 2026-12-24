/// Entry points for opening the code review pane.
#[derive(Clone, Copy, Debug, Default)]
pub enum CodeReviewPaneEntrypoint {
    /// Opened via the git diff chip (git changes button in AI control panel).
    GitDiffChip,
    /// Opened via the "View changes" button when Agent mode is done running.
    AgentModeCompleted,
    /// Opened via the "Review changes" button when Agent mode is running.
    AgentModeRunning,
    /// Opened via the "/code-review" slash command.
    SlashCommand,
    // Force opened when user accepted first diff of a conversation
    ForceOpened,
    // Opened via the agent mode diff header
    CodeDiffHeader,
    /// Opened via other means (unknown entry point).
    #[default]
    Other,
}

/// Where code review content was sent after the user action.
#[derive(Clone, Copy, Debug)]
pub enum CodeReviewContextDestination {
    /// Submitted as an inline code review request through the Warp AI path.
    AgentReview,
}
