#[derive(thiserror::Error, Debug)]
pub enum ConvertToAPITypeError {
    /// There is no API type for the given value.
    ///
    /// This means the value just be ignored during request construction.
    #[error("Ignoring value when constructing API type.")]
    Ignore,
    #[error("Encountered error converting types for MultiAgentApi request: {0:?}")]
    Other(#[from] anyhow::Error),
}

/// Unexpected errors when trying to convert an [`api::message::ToolCall`] to an [`AIAgentAction`].
#[derive(Debug, thiserror::Error)]
pub enum ToolToAIAgentActionError {
    #[error("Missing tool")]
    MissingTool,
    #[error("Could not parse args for MCP tool call: {0}")]
    CallMCPToolArgsError(String),
    #[error("Received unexpected tool")]
    UnexpectedTool,
}
