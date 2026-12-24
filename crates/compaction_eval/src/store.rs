//! Reads conversations from the app's own database.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use diesel::prelude::*;
use diesel::sqlite::SqliteConnection;
use persistence::model::AgentConversationData;
use persistence::schema::{agent_conversations, agent_tasks};
use prost::Message as _;
use warp_multi_agent_api as api;
use warp_multi_agent_api::message::Message;

use crate::case::{Case, Origin};

pub fn default_database() -> Option<PathBuf> {
    Some(
        dirs::data_dir()?
            .join("dev.simplewarp.SimpleWarp")
            .join("warp.sqlite"),
    )
}

/// Every local conversation with at least one message, opened read-only.
///
/// Stored summaries are left out: the history before them is still stored, so the evaluation
/// replays the conversation as if it had never been compacted.
pub fn load(database: &Path) -> anyhow::Result<Vec<Case>> {
    let url = format!("file:{}?mode=ro", database.display());
    let mut connection = SqliteConnection::establish(&url).context("open the database")?;
    let conversations = agent_conversations::table
        .select((
            agent_conversations::id,
            agent_conversations::conversation_id,
            agent_conversations::conversation_data,
        ))
        .order(agent_conversations::id)
        .load::<(i32, String, String)>(&mut connection)?;

    let mut cases = Vec::new();
    for (row, conversation_id, data) in conversations {
        let tasks = agent_tasks::table
            .filter(agent_tasks::conversation_id.eq(&conversation_id))
            .order(agent_tasks::id)
            .select(agent_tasks::task)
            .load::<Vec<u8>>(&mut connection)?;
        let root = tasks
            .iter()
            .filter_map(|task| api::Task::decode(task.as_slice()).ok())
            .find(|task| {
                task.dependencies
                    .as_ref()
                    .is_none_or(|dependencies| dependencies.parent_task_id.is_empty())
            });
        let Some(root) = root else { continue };
        let was_compacted = root.messages.iter().any(is_summary);
        let messages = root
            .messages
            .into_iter()
            .filter(|message| !is_summary(message))
            .collect::<Vec<_>>();
        if messages.is_empty() {
            continue;
        }
        cases.push(Case {
            id: format!("local-{row}"),
            origin: Origin::Local,
            messages,
            // After a compaction the report covers less than the messages here.
            reported_context: serde_json::from_str::<AgentConversationData>(&data)
                .ok()
                .and_then(|data| data.context_tokens)
                .filter(|_| !was_compacted),
            probes: Vec::new(),
        });
    }
    Ok(cases)
}

fn is_summary(message: &api::Message) -> bool {
    matches!(message.message, Some(Message::Summarization(_)))
}
