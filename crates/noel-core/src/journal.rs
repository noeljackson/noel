//! Reading a session journal: its bytes, its records replayed into a session, and how its last run stopped.

use super::*;

/// A session from its journal's bytes: noel's records, or pi's export.
pub(crate) fn session_state_from_bytes(
    path: &Path,
    content: &[u8],
) -> Result<SessionState, SessionError> {
    if jsonl_is_ts_session_export(content) {
        let export = read_ts_jsonl_export(path, content)?;
        let session_id = if export.session_id.trim().is_empty() {
            "recovered".to_string()
        } else {
            export.session_id.clone()
        };
        return Ok(session_state_from_export(export, session_id));
    }
    read_rust_journal(path, content)
}

/// Whether the journal's last record about its last reply is a
/// `retry_wait`: the run stopped during a retry's backoff.
pub(crate) fn waiting_retry(path: &Path) -> bool {
    let Ok(content) = fs::read(path) else {
        return false;
    };
    for line in content.split(|byte| *byte == b'\n').rev() {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        match record.get("type").and_then(Value::as_str) {
            Some("retry_wait") => return true,
            Some("partial") => {
                let streamed = ["text", "thinking"].iter().any(|key| {
                    record
                        .get(*key)
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.is_empty())
                });
                if streamed {
                    return false;
                }
            }
            Some(
                "message"
                | "messages_snapshot"
                | "compaction_checkpoint"
                | "run_finished"
                | "run_started"
                | "run_restarted",
            ) => return false,
            _ => {}
        }
    }
    false
}

pub(crate) fn read_journal_bytes(path: &Path) -> Result<Vec<u8>, SessionError> {
    let mut file = File::open(path).map_err(|source| SessionError::Open {
        path: path.to_path_buf(),
        source,
    })?;
    let mut content = Vec::new();
    file.read_to_end(&mut content)
        .map_err(|source| SessionError::Read {
            path: path.to_path_buf(),
            source,
        })?;
    Ok(content)
}

pub(crate) fn is_blank_line(line: &[u8]) -> bool {
    std::str::from_utf8(line).is_ok_and(|line| line.trim().is_empty())
}

/// Replays a Rust session journal. Only an unterminated final segment that is
/// not a whole JSON value counts as an interrupted append and is ignored; any
/// other unreadable line, including a corrupt line in the middle, is an error.
pub(crate) fn read_rust_journal(path: &Path, content: &[u8]) -> Result<SessionState, SessionError> {
    let parse_error = |source| SessionError::Parse {
        path: path.to_path_buf(),
        source,
    };
    let (records, tail) = noel_session::split_jsonl_tail(content);
    let records = std::str::from_utf8(records).map_err(|error| SessionError::Read {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, error),
    })?;
    let mut state = None;
    for line in records.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let record = serde_json::from_str::<SessionRecord>(line).map_err(parse_error)?;
        apply_session_record(&mut state, record);
    }
    if !is_blank_line(tail) {
        match serde_json::from_slice::<SessionRecord>(tail) {
            Ok(record) => apply_session_record(&mut state, record),
            Err(_) if !noel_session::is_complete_jsonl_record(tail) => {}
            Err(source) => return Err(parse_error(source)),
        }
    }
    Ok(state.unwrap_or_else(|| SessionState::new("recovered", PathBuf::from("."))))
}

pub(crate) fn apply_session_record(state: &mut Option<SessionState>, record: SessionRecord) {
    if let SessionRecord::Started { session_id, cwd } = record {
        *state = Some(SessionState::new(session_id, cwd));
        return;
    }
    // Records before the first `started` have no session to apply to.
    let Some(state) = state else {
        return;
    };
    match record {
        SessionRecord::Started { .. } | SessionRecord::Unknown => {}
        SessionRecord::Workspace(workspace) => state.workspace = Some(workspace),
        SessionRecord::Metadata {
            name,
            labels,
            parent_session_id,
        } => {
            state.name = name;
            state.labels = labels.into_iter().collect();
            state.parent_session_id = parent_session_id;
        }
        SessionRecord::Message {
            message,
            run,
            placed,
            ..
        } => {
            state.supersede_progress(&message);
            state.messages.push(message);
            // A message is progress: the active run's restarts start again.
            if let Some(active) = state
                .runs
                .last_mut()
                .filter(|run| !run.status.is_finished())
            {
                active.restarts = 0;
            }
            // Whatever started a run, a load did not: it was interrupted
            // unless a `run_finished` record follows.
            state
                .runs
                .extend(run.map(|run| Run::started(run, RunStatus::Interrupted)));
            // Submissions are placed only while a run is active: the last.
            let run_id = state.runs.last().map(|run| run.id.clone());
            state.place_queued(placed, run_id.as_deref());
        }
        SessionRecord::MessagesSnapshot { messages } => {
            state.partial = None;
            state.set_messages(messages);
        }
        SessionRecord::Tool { event } => state.tool_history.push(event),
        SessionRecord::Goal { goal } => state.goal = Some(goal),
        SessionRecord::GoalCleared { .. } => state.goal = None,
        SessionRecord::PlanMode { on } => state.plan_mode = on,
        SessionRecord::ActiveModel { model } => state.active_model = model,
        SessionRecord::ActiveAccount { account } => state.active_account = account,
        SessionRecord::ActiveThinkingLevel { level } => state.active_thinking_level = level,
        SessionRecord::CompactionSettings { settings } => state.compaction = settings,
        SessionRecord::DisabledTools { tools } => {
            state.disabled_tools = tools.into_iter().collect();
            state.active_tool_names = active_tools_with(&state.disabled_tools);
        }
        SessionRecord::Todos { todos } => state.todos = todos,
        SessionRecord::Task { record, documents } => {
            crate::apply_document_writes(&mut state.documents, documents);
            state.tasks.insert(record.id.clone(), record);
        }
        SessionRecord::Documents { writes } => {
            crate::apply_document_writes(&mut state.documents, writes);
        }
        SessionRecord::EditedFiles { paths } => state.edited_files = paths,
        SessionRecord::CodemodeStore { store } => state.codemode_store = store,
        SessionRecord::QueuedMessage { message } => {
            // A record like this one names no identity; the others keep
            // theirs (#138).
            state.queue.push(QueuedEntry::follow_up(message));
        }
        SessionRecord::QueuedMessagesSnapshot {
            messages,
            steering,
            items,
            withdrawn,
        } => {
            let aligned = items.len() == messages.len();
            state.queue = messages
                .into_iter()
                .enumerate()
                .map(|(index, content)| QueuedEntry {
                    mode: if index < steering {
                        QueueMode::Steer
                    } else {
                        QueueMode::FollowUp
                    },
                    content,
                    id: aligned.then(|| items[index].clone()).flatten(),
                })
                .collect();
            state.past_submissions.extend(
                withdrawn
                    .into_iter()
                    .map(|id| PastSubmission { id, run_id: None }),
            );
        }
        SessionRecord::Compaction { record } => state.compactions.push(record),
        SessionRecord::CompactionCheckpoint { record, messages } => {
            state.partial = None;
            state.set_messages(messages);
            state.compactions.push(record);
        }
        SessionRecord::BranchSummary { summary } => state.branch_summaries.push(summary),
        SessionRecord::Usage { usage } => state.usage = usage,
        SessionRecord::RunUsage { run_id, usage } => {
            state.run_usage.insert(run_id, usage);
        }
        SessionRecord::RetryWait { .. } => {}
        SessionRecord::RunStarted { run } => {
            state.runs.push(Run::started(run, RunStatus::Interrupted));
        }
        SessionRecord::FileSnapshot {
            id,
            path,
            before_sha,
            created,
        } => state.snapshots.push(SnapshotRef {
            id,
            path,
            before_sha,
            created,
            message_index: state.messages.len(),
            after_sha: None,
        }),
        SessionRecord::FileEdited { id, after_sha } => {
            // Ids are reused once a rewind has spent a snapshot: the
            // newest with the id is the one the edit was for.
            if let Some(snapshot) = state
                .snapshots
                .iter_mut()
                .rev()
                .find(|snapshot| snapshot.id == id)
            {
                snapshot.after_sha = Some(after_sha);
            }
        }
        SessionRecord::Rewound { messages, restore } => {
            state.rewind_to(messages, &restore);
        }
        SessionRecord::RunClosed { run_id } => {
            if let Some(run) = state.run_mut(&run_id) {
                run.close();
            }
        }
        SessionRecord::RunRestarted { run_id } => {
            if let Some(run) = state.run_mut(&run_id) {
                run.restart();
            }
        }
        SessionRecord::RunReopened { run_id } => {
            if let Some(run) = state.run_mut(&run_id) {
                run.reopen();
            }
        }
        SessionRecord::RunFinished {
            run_id,
            status,
            failure,
        } => {
            if let Some(run) = state.run_mut(&run_id) {
                run.finish(status, failure);
            }
            // The run settled what it left running.
            state.partial = None;
            state.tool_outputs.clear();
        }
        SessionRecord::Partial {
            run_id,
            attempt,
            text,
            thinking,
            append,
        } => match &mut state.partial {
            Some(partial) if append => {
                if partial.run_id == run_id && partial.attempt == attempt {
                    partial.text.push_str(&text);
                    partial.thinking.push_str(&thinking);
                }
            }
            // An append without the record it extends has nothing to
            // extend: a compaction dropped that reply's records.
            None if append => {}
            partial => {
                *partial = Some(PartialReply {
                    run_id,
                    attempt,
                    text,
                    thinking,
                })
            }
        },
        SessionRecord::ToolOutput {
            run_id,
            call_id,
            output,
            truncated,
            append,
        } => match state.tool_outputs.get_mut(&call_id) {
            Some(saved) if append => {
                if saved.run_id == run_id {
                    saved.output.push_str(&output);
                    saved.truncated |= truncated;
                }
            }
            None if append => {}
            _ => {
                state.tool_outputs.insert(
                    call_id,
                    SavedToolOutput {
                        run_id,
                        output,
                        truncated,
                    },
                );
            }
        },
    }
}

/// What the journal says about a rewind, for the documents: read afresh
/// each time from the journal, so a live session and a reloaded one agree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DocumentTimeline {
    /// The history entry of the latest rewind or undo (its `Reset` entry),
    /// if the journal holds one. A rewindable document is read as of it.
    pub rewound_at_entry: Option<u64>,
    /// How many history entries the journal makes (the id of its last, 0
    /// when none): the "end" an as-of read stops after.
    pub entries: u64,
    /// The documents as of `rewound_at_entry`, when there was a rewind.
    pub as_of_rewind: Option<BTreeMap<String, BTreeMap<String, Value>>>,
}

impl DocumentTimeline {
    /// The timeline of a journal's bytes (`path` names it in an error).
    pub fn from_bytes(path: &Path, content: &[u8]) -> Result<Self, SessionError> {
        document_timeline(path, content)
    }
}

/// Replays the journal once and reads the document timeline off it. Entry
/// ids are the history's (`history.rs`): they count the records that make an
/// entry, in journal order, and survive a compaction checkpoint, which keeps
/// every such record. A `Documents` record makes no entry, so a write made
/// before the record that makes entry N is part of the documents as of N.
/// Replays the journal's records in order and tells `at` about each one
/// after it is applied, with the id of the entry it made when it made one
/// (`None` otherwise). Entry ids are the history's (`history.rs`): they
/// count the records that make an entry, in journal order. `at` returns
/// `false` to stop: nothing after that record is replayed.
fn replay(
    path: &Path,
    content: &[u8],
    mut at: impl FnMut(&SessionState, &SessionRecord, Option<u64>) -> bool,
) -> Result<(), SessionError> {
    let records = std::str::from_utf8(content).map_err(|error| SessionError::Read {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, error),
    })?;
    let mut state: Option<SessionState> = None;
    let mut entries: u64 = 0;
    for line in records.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<SessionRecord>(line) else {
            // What the session does not read (a torn tail) is not replayed.
            continue;
        };
        let makes_entry = history_record(&record).is_some();
        apply_session_record(&mut state, record.clone());
        let entry = makes_entry.then(|| {
            entries += 1;
            entries
        });
        if let Some(state) = &state
            && !at(state, &record, entry)
        {
            break;
        }
    }
    Ok(())
}

pub(crate) fn document_timeline(
    path: &Path,
    content: &[u8],
) -> Result<DocumentTimeline, SessionError> {
    let mut timeline = DocumentTimeline::default();
    replay(path, content, |state, record, entry| {
        if let Some(id) = entry {
            timeline.entries = id;
            if matches!(record, SessionRecord::MessagesSnapshot { .. }) {
                timeline.rewound_at_entry = Some(id);
                // The documents as of this rewind are the state now; the
                // writes after it are not part of them.
                timeline.as_of_rewind = Some(state.documents.clone());
            }
        }
        true
    })?;
    Ok(timeline)
}

/// The session as it stood when the record that made entry `entry` was
/// applied: every record up to and including that one, and none after it.
/// An entry the journal does not reach is its end. A journal with no entry
/// at all is `None` (it has no session yet).
pub(crate) fn state_as_of(
    path: &Path,
    content: &[u8],
    entry: u64,
) -> Result<Option<SessionState>, SessionError> {
    let mut stopped: Option<SessionState> = None;
    replay(path, content, |state, _record, made| {
        if made == Some(entry) {
            stopped = Some(state.clone());
            return false;
        }
        true
    })?;
    if stopped.is_none() {
        // The entry is past the journal's end: the end is the state.
        replay(path, content, |state, _record, _made| {
            stopped = Some(state.clone());
            true
        })?;
    }
    Ok(stopped)
}
