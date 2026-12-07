//! Upstream pi's RPC records (`packages/coding-agent/src/modes/rpc` and
//! `modes/json-event.ts`): the commands read from stdin, the responses and
//! session events written to stdout, and how noel's messages and turn events
//! map onto them. Fields keep upstream's order.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use noel_ai::{ChatToolCall, MediaInput, ModelRef, StreamEvent};
use noel_config::{
    model_context_window, LoadedConfig, ModelCost, ModelDefinition, ProviderApi, SourceInfo,
    ThinkingLevelMap,
};
use noel_core::controller::{Outcome, Queue, Repeat, SubmissionState};
use noel_core::{
    CompactionRecord, ConversationMessage, MessageRole, RunStatus, Runtime, SessionState,
    ToolEvent, TurnEvent, RETRY_CANCELLED,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The upstream additions this RPC mode speaks, in `get_state`.
pub(crate) const RPC_EXTENSIONS: [&str; 4] =
    ["run-id", "expected-run-id", "request-id", "resume-run"];

/// Upstream's reply to a prompt while a run is active.
pub(crate) const BUSY: &str = "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message.";

/// The reply to a queued prompt with a `requestId`, which only names runs.
pub(crate) const QUEUED_REQUEST: &str =
    "a prompt with requestId starts a run; send it when no run is active";

/// Upstream's error text for an aborted model request.
const ABORTED: &str = "Request was aborted";

/// Upstream commands noel does not implement; any other type is unknown.
const UNSUPPORTED: &[&str] = &[
    "abort_bash",
    "bash",
    "clone",
    "cycle_model",
    "cycle_thinking_level",
    "export_html",
    "fork",
    "get_available_models",
    "get_available_thinking_levels",
    "get_entries",
    "get_fork_messages",
    "get_session_stats",
    "get_tree",
    "set_auto_compaction",
];

// Commands.

/// One stdin line that parsed as JSON.
pub(crate) struct Request {
    /// Echoed in the response whatever its JSON type, as upstream does.
    pub id: Option<Value>,
    /// The command's `type`, which names it in the response.
    pub kind: Option<String>,
    /// The command, or why it is not one noel can run.
    pub command: Result<Command, String>,
}

impl Request {
    /// Parses one line; the error is upstream's parse response text.
    pub fn parse(line: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(line)
            .map_err(|error| format!("Failed to parse command: {error}"))?;
        let id = value.get("id").cloned();
        let kind = value.get("type").and_then(Value::as_str).map(str::to_owned);
        let command = serde_json::from_value(value).map_err(|error| match &kind {
            Some(kind) => format!("Invalid {kind} command: {error}"),
            None => format!("Invalid command: {error}"),
        });
        Ok(Self { id, kind, command })
    }

    /// The reply to a type noel does not handle.
    pub fn unknown(&self) -> Reply {
        let kind = self.kind.as_deref().unwrap_or_default();
        Err(if UNSUPPORTED.contains(&kind) {
            format!("Unsupported command: {kind}")
        } else {
            format!("Unknown command: {kind}")
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Command {
    Prompt(Input),
    Steer(Input),
    FollowUp(Input),
    Abort {
        expected_run_id: Option<String>,
    },
    ResumeRun {
        expected_run_id: String,
    },
    AbortRetry,
    SetAutoRetry {
        enabled: bool,
    },
    ClearQueue,
    NewSession {
        parent_session: Option<String>,
    },
    SwitchSession {
        session_path: String,
    },
    GetState,
    GetMessages,
    GetLastAssistantText,
    GetCommands,
    SetModel {
        provider: String,
        model_id: String,
    },
    SetThinkingLevel {
        level: String,
    },
    SetSteeringMode {
        mode: QueueMode,
    },
    SetFollowUpMode {
        mode: QueueMode,
    },
    Compact {
        custom_instructions: Option<String>,
    },
    SetSessionName {
        name: String,
    },
    /// The answer to a dialog. noel opens none, so it is ignored, as
    /// upstream ignores one whose request is not waiting.
    ExtensionUiResponse,
    #[serde(other)]
    Other,
}

/// The message of a `prompt`, `steer` or `follow_up`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Input {
    pub message: String,
    #[serde(default)]
    pub images: Vec<Image>,
    /// How a prompt sent during a run is queued.
    pub streaming_behavior: Option<StreamingBehavior>,
    /// The run a queued message is meant for.
    pub expected_run_id: Option<String>,
    /// The client's id for a prompt: a prompt that repeats it gets the run
    /// the first one started.
    pub request_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Image {
    pub data: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StreamingBehavior {
    Steer,
    FollowUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum QueueMode {
    All,
    OneAtATime,
}

impl QueueMode {
    /// noel delivers everything queued at once (see the non-parity register's
    /// "Batched Queue and Steering Dispatch"), so only `all` is accepted.
    pub fn reply(self) -> Reply {
        match self {
            QueueMode::All => Ok(None),
            QueueMode::OneAtATime => {
                Err("noel delivers queued messages together; only \"all\" is supported".into())
            }
        }
    }
}

// Responses.

/// A command's outcome: its data (some commands have none) or an error.
pub(crate) type Reply = Result<Option<Data>, String>;

#[derive(Serialize)]
pub(crate) struct Response<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a Value>,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<&'a str>,
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Data>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl<'a> Response<'a> {
    pub fn new(id: Option<&'a Value>, command: Option<&'a str>, reply: Reply) -> Self {
        let (success, data, error) = match reply {
            Ok(data) => (true, data, None),
            Err(error) => (false, None, Some(error)),
        };
        Self {
            id,
            kind: "response",
            command,
            success,
            data,
            error,
        }
    }

    pub fn to(request: &'a Request, reply: Reply) -> Self {
        Self::new(request.id.as_ref(), request.kind.as_deref(), reply)
    }

    /// A line that is not JSON: no id, and the command `parse`.
    pub fn parse_error(error: String) -> Self {
        Self::new(None, Some("parse"), Err(error))
    }
}

#[derive(Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub(crate) enum Data {
    Disposition {
        disposition: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    State(Box<State>),
    Messages {
        messages: Vec<Message>,
    },
    Text {
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Queue {
        steering: Vec<String>,
        follow_up: Vec<String>,
    },
    Model(Box<Model>),
    Cancelled {
        cancelled: bool,
    },
    Compaction(Compaction),
    Commands {
        commands: Vec<SlashCommand>,
    },
}

/// A command a prompt can run, in `get_commands`: a prompt template by its
/// name, or a skill as `skill:<name>`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SlashCommand {
    name: String,
    description: String,
    source: &'static str,
    source_info: CommandSource,
}

/// Upstream's `SourceInfo`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CommandSource {
    path: String,
    source: String,
    scope: &'static str,
    origin: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_dir: Option<String>,
}

impl SlashCommand {
    fn new(name: String, description: &str, source: &'static str, info: &SourceInfo) -> Self {
        Self {
            name,
            description: description.to_owned(),
            source,
            source_info: CommandSource {
                path: info.path.display().to_string(),
                source: info.source.clone(),
                scope: info.scope.as_str(),
                origin: info.origin(),
                base_dir: info.base_dir.as_ref().map(|dir| dir.display().to_string()),
            },
        }
    }
}

impl Data {
    pub fn started(run_id: &str) -> Self {
        Data::Disposition {
            disposition: "started",
            run_id: Some(run_id.to_owned()),
        }
    }

    pub fn queued() -> Self {
        Data::Disposition {
            disposition: "queued",
            run_id: None,
        }
    }

    /// The reply to a prompt that repeats the `requestId` of an earlier
    /// one, which starts nothing: `started` until its run has finished,
    /// `handled` after.
    pub fn repeated(repeat: &Repeat) -> Self {
        let (disposition, run_id) = match &repeat.state {
            SubmissionState::Placed { run_id } => ("started", Some(run_id.clone())),
            SubmissionState::Settled { run_id, .. } => ("handled", Some(run_id.clone())),
            // Only prompts carry a requestId here, and a prompt starts a
            // run; a session another mode queued into may name others.
            SubmissionState::Queued(_) => ("queued", None),
            SubmissionState::Withdrawn => ("handled", None),
        };
        Data::Disposition {
            disposition,
            run_id,
        }
    }

    /// `get_commands`: the prompt templates, then the skills, as upstream
    /// lists them. noel has no extension commands to list before them.
    pub fn commands(config: &LoadedConfig) -> Self {
        let templates = config.prompt_templates.iter().map(|template| {
            let name = template.name.clone();
            SlashCommand::new(name, &template.description, "prompt", &template.source_info)
        });
        let skills = config.skills.iter().map(|skill| {
            let name = format!("skill:{}", skill.name);
            SlashCommand::new(name, &skill.description, "skill", &skill.source_info)
        });
        Data::Commands {
            commands: templates.chain(skills).collect(),
        }
    }

    /// `get_messages`: the conversation as saved.
    pub fn messages(session: &SessionState) -> Self {
        Data::Messages {
            messages: session
                .messages
                .iter()
                .map(|message| Message::saved(message, session))
                .collect(),
        }
    }

    /// `get_last_assistant_text`: the latest reply's text, if it has any.
    pub fn last_assistant_text(session: &SessionState) -> Self {
        let text = session
            .messages
            .iter()
            .rfind(|message| message.role == MessageRole::Assistant)
            .map(|message| message.content.trim())
            .filter(|text| !text.is_empty());
        Data::Text {
            text: text.map(str::to_owned),
        }
    }
}

/// `get_state`'s data, with the extensions after upstream's fields.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct State {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<Model>,
    pub thinking_level: String,
    pub is_streaming: bool,
    pub is_compacting: bool,
    pub steering_mode: &'static str,
    pub follow_up_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_file: Option<String>,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    pub auto_compaction_enabled: bool,
    pub message_count: usize,
    pub pending_message_count: usize,
    pub rpc_extensions: [&'static str; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<LastRun>,
}

/// `get_state.lastRun`: the session's last run, and for an interrupted run
/// what continuing it starts with.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LastRun {
    run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    status: RunStatus,
    /// `model` when the saved context needs a model request, `tools` when
    /// the last reply has tool calls without results.
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pending_tools: Vec<PendingTool>,
}

/// A tool call an interrupted run has no result for. Continuing the run
/// runs it again only if it is `replaySafe`.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingTool {
    id: String,
    name: String,
    replay_safe: bool,
}

impl LastRun {
    pub fn of(runtime: &Runtime) -> Option<Self> {
        let session = runtime.session();
        let run = session.runs.last()?;
        let mut last = Self {
            run_id: run.id.clone(),
            request_id: run.request_id.clone(),
            status: run.status,
            phase: None,
            pending_tools: Vec::new(),
        };
        if run.status == RunStatus::Interrupted {
            if let Some((_, calls)) = session.pending_tool_calls() {
                last.phase = Some("tools");
                last.pending_tools = calls
                    .into_iter()
                    .map(|call| PendingTool {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        replay_safe: runtime.replay_safe(&call.name),
                    })
                    .collect();
            } else if session.has_unfinished_turn() {
                last.phase = Some("model");
            }
        }
        Some(last)
    }
}

/// Upstream's model object, with the fields noel's model definition has, in
/// upstream's order. `baseUrl`, `thinkingLevelMap`, and `maxTokens` are
/// left out for a model whose definition has none.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Model {
    pub id: String,
    pub name: String,
    pub api: ProviderApi,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    pub reasoning: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_level_map: Option<ThinkingLevelMap>,
    pub input: Vec<String>,
    pub cost: ModelCost,
    pub context_window: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
}

impl From<&ModelDefinition> for Model {
    fn from(definition: &ModelDefinition) -> Self {
        Self {
            id: definition.id.clone(),
            name: definition
                .name
                .clone()
                .unwrap_or_else(|| definition.id.clone()),
            api: definition.api.clone(),
            provider: definition.provider.clone(),
            base_url: definition.base_url.clone(),
            reasoning: definition.reasoning(),
            thinking_level_map: definition.thinking_level_map.clone(),
            // Upstream's defaults for a model that does not say.
            input: definition
                .input
                .clone()
                .unwrap_or_else(|| vec!["text".to_owned()]),
            cost: definition.cost.clone().unwrap_or_default(),
            context_window: model_context_window(definition),
            max_tokens: definition.max_tokens,
        }
    }
}

impl Model {
    /// The session's model as requests are built for it (see
    /// `model_definition`); `None` if nothing is known of it.
    pub fn configured(config: &LoadedConfig, model: &ModelRef) -> Option<Self> {
        crate::model_definition(config, model).map(|definition| Self::from(&*definition))
    }
}

/// A compaction's result: noel's checkpoint summary and what it replaced.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Compaction {
    summary: String,
    details: CompactionDetails,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompactionDetails {
    omitted_messages: usize,
    retained_messages: usize,
}

impl From<&CompactionRecord> for Compaction {
    fn from(record: &CompactionRecord) -> Self {
        Self {
            summary: record.summary.clone(),
            details: CompactionDetails {
                omitted_messages: record.omitted_messages,
                retained_messages: record.retained_messages,
            },
        }
    }
}

// Messages.

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "role",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Message {
    System {
        content: String,
    },
    User {
        content: Vec<Content>,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<u64>,
    },
    Assistant(Assistant),
    ToolResult {
        tool_call_id: String,
        tool_name: String,
        content: Vec<Content>,
        is_error: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        timestamp: Option<u64>,
    },
}

impl Message {
    /// A user message: its text, then its images.
    fn user(message: &ConversationMessage, timestamp: Option<u64>) -> Self {
        Message::User {
            content: Content::text_and_images(&message.content, &message.media),
            timestamp,
        }
    }

    /// A saved reply: its thinking, text and tool calls, and how it stopped.
    /// An aborted reply has upstream's stop reason and error text for an
    /// aborted request.
    fn reply(message: &ConversationMessage) -> Self {
        let mut content = Vec::new();
        if !message.thinking.is_empty() {
            content.push(Content::Thinking {
                thinking: message.thinking.clone(),
            });
        }
        if !message.content.is_empty() {
            content.push(Content::text(&message.content));
        }
        content.extend(message.tool_calls.iter().map(Content::tool_call));
        let (stop_reason, error_message) = if message.aborted {
            ("aborted", Some(ABORTED.to_owned()))
        } else {
            (stop_reason(None, !message.tool_calls.is_empty()), None)
        };
        Message::Assistant(Assistant {
            content,
            stop_reason,
            error_message,
            ..Assistant::default()
        })
    }

    /// A message as the session saved it. The journal keeps no timestamps,
    /// usage, model or timings, so those fields are left out.
    pub fn saved(message: &ConversationMessage, session: &SessionState) -> Self {
        match message.role {
            MessageRole::System => Message::System {
                content: message.content.clone(),
            },
            MessageRole::User => Message::user(message, None),
            MessageRole::Assistant => Message::reply(message),
            MessageRole::Tool => {
                let event = tool_event(session, message);
                Message::ToolResult {
                    tool_call_id: message
                        .tool_call_id
                        .clone()
                        .or_else(|| event.map(|event| event.id.clone()))
                        .unwrap_or_default(),
                    tool_name: message.tool_name.clone().unwrap_or_default(),
                    content: Content::text_and_images(&message.content, &message.media),
                    is_error: event.is_some_and(|event| event.is_error),
                    duration_ms: None,
                    timestamp: None,
                }
            }
        }
    }
}

/// The run of a saved tool result: by call id, or for a tool command run
/// without the model (`/bash ls`), the latest run of that tool with this
/// output.
fn tool_event<'a>(
    session: &'a SessionState,
    message: &ConversationMessage,
) -> Option<&'a ToolEvent> {
    session
        .tool_history
        .iter()
        .rev()
        .find(|event| match &message.tool_call_id {
            Some(id) => &event.id == id,
            None => {
                message.tool_name.as_ref() == Some(&event.name) && event.result == message.content
            }
        })
}

/// An assistant message. Streamed replies carry the run's model and usage;
/// a saved reply only its content and how it stopped.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Assistant {
    content: Vec<Content>,
    #[serde(skip_serializing_if = "Option::is_none")]
    api: Option<ProviderApi>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<Usage>,
    stop_reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    raw_stop_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_level: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Content {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
    },
    Image {
        data: String,
        mime_type: String,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
}

impl Content {
    fn text(text: &str) -> Self {
        Content::Text {
            text: text.to_owned(),
        }
    }

    /// A text block, then one block per image (a user's attachments, or
    /// the images of a tool result).
    fn text_and_images(text: &str, images: &[MediaInput]) -> Vec<Self> {
        let mut content = vec![Content::text(text)];
        content.extend(images.iter().map(|image| Content::Image {
            data: image.data_base64.clone(),
            mime_type: image.mime_type.clone(),
        }));
        content
    }

    fn tool_call(call: &ChatToolCall) -> Self {
        Content::ToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: parse_arguments(&call.arguments),
        }
    }

    /// The kind and text of a text or thinking block.
    fn streamed(&self) -> Option<(Block, &str)> {
        match self {
            Content::Text { text } => Some((Block::Text, text)),
            Content::Thinking { thinking } => Some((Block::Thinking, thinking)),
            Content::Image { .. } | Content::ToolCall { .. } => None,
        }
    }
}

/// A content block that streams in deltas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    Text,
    Thinking,
}

impl Block {
    fn open(self) -> Content {
        match self {
            Block::Text => Content::text(""),
            Block::Thinking => Content::Thinking {
                thinking: String::new(),
            },
        }
    }

    fn start(self, content_index: usize) -> AssistantEvent<'static> {
        match self {
            Block::Text => AssistantEvent::TextStart { content_index },
            Block::Thinking => AssistantEvent::ThinkingStart { content_index },
        }
    }

    fn delta(self, content_index: usize, delta: &str) -> AssistantEvent<'_> {
        match self {
            Block::Text => AssistantEvent::TextDelta {
                content_index,
                delta,
            },
            Block::Thinking => AssistantEvent::ThinkingDelta {
                content_index,
                delta,
            },
        }
    }

    fn end(self, content_index: usize, content: &str) -> AssistantEvent<'_> {
        match self {
            Block::Text => AssistantEvent::TextEnd {
                content_index,
                content,
            },
            Block::Thinking => AssistantEvent::ThinkingEnd {
                content_index,
                content,
            },
        }
    }
}

/// Token usage. Providers report input and output tokens to noel; cache
/// tokens and costs are not tracked and stay zero.
#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Usage {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    total_tokens: u64,
    cost: Cost,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Cost {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    total: u64,
    /// Whether `total` is a provider-reported billed cost. Present exactly
    /// when the usage went through cost accounting (upstream's
    /// `calculateCost` sets it false); a reply cut off before the final
    /// usage chunk never has one, and the field stays absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    total_from_provider: Option<bool>,
}

impl Usage {
    /// Usage the provider reported with its final accounting: cost ran, so
    /// `total` is a computed total and the field says so.
    fn new(input: u64, output: u64) -> Self {
        Self {
            input,
            output,
            total_tokens: input.saturating_add(output),
            cost: Cost {
                total_from_provider: Some(false),
                ..Cost::default()
            },
            ..Self::default()
        }
    }
}

// Events.

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Event<'a> {
    AgentStart {
        run_id: &'a str,
    },
    AgentEnd {
        messages: &'a [Message],
        will_retry: bool,
    },
    AgentSettled {
        aborted: bool,
        run_id: &'a str,
    },
    TurnStart,
    TurnEnd {
        message: &'a Message,
        tool_results: &'a [Message],
    },
    MessageStart {
        message: &'a Message,
    },
    MessageUpdate {
        usage: Usage,
        assistant_message_event: AssistantEvent<'a>,
    },
    MessageEnd {
        message: &'a Message,
    },
    ToolExecutionStart {
        tool_call_id: &'a str,
        tool_name: &'a str,
        args: Value,
    },
    ToolExecutionUpdate {
        tool_call_id: &'a str,
        tool_name: &'a str,
        args: Value,
        partial_result: ExecutionResult<'a>,
    },
    ToolExecutionEnd {
        tool_call_id: &'a str,
        tool_name: &'a str,
        result: ExecutionResult<'a>,
        is_error: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    QueueUpdate {
        steering: Vec<String>,
        follow_up: Vec<String>,
    },
    AutoRetryStart {
        attempt: u64,
        max_attempts: u64,
        delay_ms: u64,
        error_message: &'a str,
    },
    AutoRetryEnd {
        success: bool,
        attempt: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        final_error: Option<&'a str>,
    },
    CompactionStart {
        reason: &'static str,
    },
    CompactionEnd {
        reason: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<Compaction>,
        aborted: bool,
        will_retry: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_message: Option<&'a str>,
    },
    SessionInfoChanged {
        name: &'a str,
    },
    ThinkingLevelChanged {
        level: &'a str,
    },
    /// Upstream's notification (`ctx.ui.notify`), which expects no answer.
    ExtensionUiRequest {
        id: String,
        method: &'static str,
        message: &'a str,
        notify_type: &'static str,
    },
}

impl<'a> Event<'a> {
    /// A warning for whoever drives noel, such as an account failover
    /// switch.
    pub fn warning(id: String, message: &'a str) -> Self {
        Self::ExtensionUiRequest {
            id,
            method: "notify",
            message,
            notify_type: "warning",
        }
    }
}

/// `message_update`'s event: a content block's start, delta or end.
#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum AssistantEvent<'a> {
    TextStart {
        content_index: usize,
    },
    TextDelta {
        content_index: usize,
        delta: &'a str,
    },
    TextEnd {
        content_index: usize,
        content: &'a str,
    },
    ThinkingStart {
        content_index: usize,
    },
    ThinkingDelta {
        content_index: usize,
        delta: &'a str,
    },
    ThinkingEnd {
        content_index: usize,
        content: &'a str,
    },
    ToolcallStart {
        content_index: usize,
        id: &'a str,
        tool_name: &'a str,
    },
    ToolcallDelta {
        content_index: usize,
        delta: &'a str,
    },
    ToolcallEnd {
        content_index: usize,
        tool_call: &'a Content,
    },
}

/// A tool's result, or what it has printed so far: its output as text,
/// and for a running `codemode` call its nested calls (`details.calls`).
#[derive(Serialize)]
pub(crate) struct ExecutionResult<'a> {
    content: &'a [Content],
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<serde_json::Value>,
}

/// Where records go, in order.
pub(crate) type Sink<'s> = &'s mut dyn FnMut(Event<'_>);

// The queue.

/// `queue_update`: what is queued. Steering joins a run's next provider
/// round; follow-ups start another turn when the run would end. Both are
/// delivered batched, like the TUI's queue.
pub(crate) fn queue_update(queue: &Queue) -> Event<'static> {
    Event::QueueUpdate {
        steering: queue.steering(),
        follow_up: queue.follow_ups(),
    }
}

// Runs.

/// What a run's assistant messages name.
pub(crate) struct Source {
    pub api: ProviderApi,
    pub provider: String,
    pub model: String,
    pub thinking_level: String,
}

/// What the next engine call of a run reports first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Prompt {
    /// The prompt that started the run.
    Initial,
    /// Follow-ups taken from the queue, announced by a queue_update.
    FollowUps,
}

/// Writes one run's records from the engine's events. A run is one upstream
/// run whatever its engine calls (one per batch of follow-ups): agent_start,
/// its turns, agent_end, and one agent_settled. As upstream does, a run that
/// drops a reply to ask again (a retry, or a compaction after a context
/// overflow) ends that reply's turn with agent_end and starts over with
/// another agent_start, under the same run id.
pub(crate) struct Recorder {
    run_id: String,
    source: Source,
    /// The messages since the last agent_start, for agent_end.
    messages: Vec<Message>,
    prompt: Option<Prompt>,
    /// Whether the current engine call reported a round.
    reported_round: bool,
    round: Option<Round>,
    reply: Option<Streaming>,
    /// Tools started and not ended, in the order they started (#143: one
    /// slot, which a second tool overwrote).
    tools: Vec<ChatToolCall>,
    /// The retry not yet reported as ended, and the error it ended with if
    /// the engine has reported one.
    retry: Option<(u64, Option<String>)>,
    compaction: CompactionPhase,
    /// agent_end is written and nothing has started since.
    ended: bool,
}

/// Where the run's compaction is (#143: two flags, reset at different
/// points).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum CompactionPhase {
    #[default]
    None,
    /// The reply ran out of context: the next compaction answers it.
    Overflowed,
    /// A compaction runs; `overflow` when it answers an overflow (its
    /// reason, and the run asks again once it succeeds).
    Running { overflow: bool },
}

/// An open turn: when it started and where its reply is in the run's
/// messages. The reply's tool results follow it there.
struct Round {
    started: Instant,
    reply: Option<usize>,
}

/// The assistant message streaming in, and its block taking deltas.
struct Streaming {
    assistant: Assistant,
    open: Option<usize>,
}

impl Recorder {
    pub fn start(run_id: String, source: Source, sink: Sink) -> Self {
        sink(Event::AgentStart { run_id: &run_id });
        Self {
            run_id,
            source,
            messages: Vec::new(),
            prompt: None,
            reported_round: false,
            round: None,
            reply: None,
            tools: Vec::new(),
            retry: None,
            compaction: CompactionPhase::None,
            ended: false,
        }
    }

    pub fn id(&self) -> &str {
        &self.run_id
    }

    pub fn compacting(&self) -> bool {
        matches!(self.compaction, CompactionPhase::Running { .. })
    }

    /// An engine call starts with `prompt`, or continues a stopped run.
    pub fn call(&mut self, prompt: Option<Prompt>) {
        self.prompt = prompt;
        self.reported_round = false;
    }

    pub fn record(&mut self, event: &TurnEvent, queue: &Queue, sink: Sink) {
        match event {
            TurnEvent::RoundStarted => {
                self.reported_round = true;
                self.start_round(sink);
            }
            // The saved reply is reported again, as saved, so the turn's
            // records end with messages they reported.
            TurnEvent::RoundResumed(reply) => {
                self.reported_round = true;
                self.start_round(sink);
                self.add(Message::reply(reply), sink);
                if let Some(round) = &mut self.round {
                    round.reply = Some(self.messages.len() - 1);
                }
            }
            // A user hook's notice is a system message (Claude's
            // non-blocking hook error): shown, changing nothing.
            TurnEvent::Notice(text) => {
                self.start_round(sink);
                self.add(
                    Message::System {
                        content: text.clone(),
                    },
                    sink,
                );
            }
            TurnEvent::MessageAdded(message) if message.role == MessageRole::Assistant => {
                let raw = self
                    .reply
                    .as_ref()
                    .and_then(|reply| reply.assistant.raw_stop_reason.as_deref());
                let stop = stop_reason(raw, !message.tool_calls.is_empty());
                self.end_reply(stop, None, sink);
            }
            TurnEvent::MessageAdded(message) => self.add_user(message, queue, sink),
            TurnEvent::Provider(event) => self.stream(event, sink),
            TurnEvent::RetryStarted(notice) => {
                self.drop_reply("error", Some(&notice.error_message), true, sink);
                self.retry = Some((notice.attempt, None));
                sink(Event::AutoRetryStart {
                    attempt: notice.attempt,
                    max_attempts: notice.max_attempts,
                    delay_ms: notice.delay_ms,
                    error_message: &notice.error_message,
                });
            }
            TurnEvent::RetryFinished {
                attempt,
                error: None,
            } => {
                self.retry = None;
                sink(Event::AutoRetryEnd {
                    success: true,
                    attempt: *attempt,
                    final_error: None,
                });
            }
            // Upstream reports a retry that failed after the agent_end of
            // its last reply: now if that is written, else when it is.
            TurnEvent::RetryFinished { attempt, error } => {
                self.retry = Some((*attempt, error.clone()));
                if self.ended {
                    self.end_retry(None, sink);
                }
            }
            TurnEvent::Overflowed { error } => {
                let stop = if error.is_some() { "error" } else { "length" };
                self.drop_reply(stop, error.as_deref(), false, sink);
                self.compaction = CompactionPhase::Overflowed;
            }
            TurnEvent::ToolStarted { call } => {
                sink(Event::ToolExecutionStart {
                    tool_call_id: &call.id,
                    tool_name: &call.name,
                    args: parse_arguments(&call.arguments),
                });
                self.tools.push(call.clone());
            }
            TurnEvent::ToolUpdate { call, output } => {
                // Like upstream's bash, the report that the command starts
                // has no content.
                let content = (!output.is_empty()).then(|| Content::text(output));
                sink(Event::ToolExecutionUpdate {
                    tool_call_id: &call.id,
                    tool_name: &call.name,
                    args: parse_arguments(&call.arguments),
                    partial_result: ExecutionResult {
                        content: content.as_slice(),
                        details: None,
                    },
                });
            }
            TurnEvent::NestedToolCalls { call, calls } => {
                sink(Event::ToolExecutionUpdate {
                    tool_call_id: &call.id,
                    tool_name: &call.name,
                    args: parse_arguments(&call.arguments),
                    partial_result: ExecutionResult {
                        content: &[],
                        details: Some(serde_json::json!({ "calls": calls })),
                    },
                });
            }
            TurnEvent::ToolOutput {
                call,
                output,
                images,
                is_error,
                duration,
            } => {
                let content = Content::text_and_images(output, images);
                self.tool_output(call, content, *is_error, duration.map(millis), sink);
            }
            // The compaction's end reports it.
            TurnEvent::HistoryRewritten(_) => {}
            TurnEvent::CompactionStarted => {
                self.compaction = CompactionPhase::Running {
                    overflow: self.compaction == CompactionPhase::Overflowed,
                };
                sink(Event::CompactionStart {
                    reason: self.compaction_reason(),
                });
            }
            TurnEvent::CompactionFinished(record) => self.end_compaction(Ok(record), sink),
            TurnEvent::CompactionFailed(error) => self.end_compaction(Err(error), sink),
            TurnEvent::RoundFinished | TurnEvent::RunTerminated => self.end_round(sink),
            TurnEvent::ToolFinished { .. } | TurnEvent::TodosUpdated(_) => {}
        }
    }

    /// Reports what an engine call saved without reporting: a tool command
    /// (`/bash ls`) runs its tool without the model and reports nothing.
    /// `messages` are those the call added to `session`.
    pub fn unreported(
        &mut self,
        messages: &[ConversationMessage],
        session: &SessionState,
        queue: &Queue,
        sink: Sink,
    ) {
        if self.reported_round {
            return;
        }
        for message in messages {
            match message.role {
                MessageRole::User => self.add_user(message, queue, sink),
                _ => self.add(Message::saved(message, session), sink),
            }
        }
    }

    /// Ends the run: closes what an abort or a failure left open, then
    /// agent_end, unless the run ended with a reply it had dropped, and
    /// agent_settled.
    pub fn finish(mut self, outcome: &Outcome, sink: Sink) {
        let aborted = matches!(outcome, Outcome::Aborted);
        let error = outcome.error();
        if self.ended {
            // Only the compaction that was to recover the dropped reply can
            // still be open.
            self.interrupt_compaction(error, sink);
        } else {
            if !matches!(outcome, Outcome::Completed) {
                self.stop(error, sink);
            }
            self.end_agent(false, sink);
        }
        // A retry the engine did not report as ended: an abort cancelled it.
        self.end_retry(error, sink);
        sink(Event::AgentSettled {
            aborted,
            run_id: &self.run_id,
        });
    }

    /// Ends the turn of a reply the run drops to ask again, as upstream
    /// does: the reply as it is (`error` is `None` for one cut off at the
    /// output limit), turn_end, and agent_end.
    fn drop_reply(
        &mut self,
        stop: &'static str,
        error: Option<&str>,
        will_retry: bool,
        sink: Sink,
    ) {
        self.end_reply(stop, error, sink);
        self.end_round(sink);
        self.end_agent(will_retry, sink);
    }

    fn end_agent(&mut self, will_retry: bool, sink: Sink) {
        sink(Event::AgentEnd {
            messages: &self.messages,
            will_retry,
        });
        self.messages.clear();
        self.ended = true;
    }

    /// Reports the open retry, if any, as failed: with the error the engine
    /// reported, else `error`, else as cancelled.
    fn end_retry(&mut self, error: Option<&str>, sink: Sink) {
        if let Some((attempt, reported)) = self.retry.take() {
            let final_error = reported.as_deref().or(error).unwrap_or(RETRY_CANCELLED);
            sink(Event::AutoRetryEnd {
                success: false,
                attempt,
                final_error: Some(final_error),
            });
        }
    }

    fn compaction_reason(&self) -> &'static str {
        match self.compaction {
            CompactionPhase::Overflowed | CompactionPhase::Running { overflow: true } => "overflow",
            _ => "threshold",
        }
    }

    /// Ends a compaction the engine left open when it stopped (`error` is
    /// `None` for an abort).
    fn interrupt_compaction(&mut self, error: Option<&str>, sink: Sink) {
        if let CompactionPhase::Running { .. } = self.compaction {
            sink(Event::CompactionEnd {
                reason: self.compaction_reason(),
                result: None,
                aborted: error.is_none(),
                will_retry: false,
                error_message: error,
            });
        }
        // The overflow went with the stop: nothing asks again.
        self.compaction = CompactionPhase::None;
    }

    /// Closes what the engine left open when it stopped (`error` is `None`
    /// for an abort), and reports the stop as upstream does: as the reply of
    /// the turn awaiting one, or of a new turn, with no further delivery.
    fn stop(&mut self, error: Option<&str>, sink: Sink) {
        let message = error.unwrap_or(ABORTED);
        for call in std::mem::take(&mut self.tools) {
            let content = vec![Content::text(error.unwrap_or("Operation aborted"))];
            self.tool_output(&call, content, true, None, sink);
        }
        self.interrupt_compaction(error, sink);
        let awaiting_reply = self.reply.is_some()
            || self
                .round
                .as_ref()
                .is_some_and(|round| round.reply.is_none());
        if !awaiting_reply {
            self.end_round(sink);
            self.start_round(sink);
        }
        let stop = if error.is_some() { "error" } else { "aborted" };
        self.end_reply(stop, Some(message), sink);
        self.end_round(sink);
    }

    fn add(&mut self, message: Message, sink: Sink) {
        sink(Event::MessageStart { message: &message });
        sink(Event::MessageEnd { message: &message });
        self.messages.push(message);
    }

    fn add_user(&mut self, message: &ConversationMessage, queue: &Queue, sink: Sink) {
        // Steering and follow-ups leave the queue as they are delivered.
        if self.prompt.take() != Some(Prompt::Initial) {
            sink(queue_update(queue));
        }
        self.add(Message::user(message, Some(now())), sink);
    }

    fn start_round(&mut self, sink: Sink) {
        // The run starts over after a reply it dropped.
        if std::mem::take(&mut self.ended) {
            sink(Event::AgentStart {
                run_id: &self.run_id,
            });
        }
        sink(Event::TurnStart);
        self.round = Some(Round {
            started: Instant::now(),
            reply: None,
        });
    }

    fn end_round(&mut self, sink: Sink) {
        if let Some(Round {
            reply: Some(reply), ..
        }) = self.round.take()
        {
            sink(Event::TurnEnd {
                message: &self.messages[reply],
                tool_results: &self.messages[reply + 1..],
            });
        }
    }

    fn stream(&mut self, event: &StreamEvent, sink: Sink) {
        let reply = match &mut self.reply {
            Some(reply) => reply,
            None => {
                let reply = Streaming::new(&self.source);
                sink(Event::MessageStart {
                    message: &Message::Assistant(reply.assistant.clone()),
                });
                self.reply.insert(reply)
            }
        };
        match event {
            StreamEvent::Text(delta) => reply.delta(Block::Text, delta, sink),
            StreamEvent::Thinking(delta) => reply.delta(Block::Thinking, delta, sink),
            StreamEvent::ToolCall {
                id,
                name,
                arguments,
            } => reply.tool_call(id, name, arguments, sink),
            StreamEvent::Usage {
                input_tokens,
                output_tokens,
            } => reply.assistant.usage = Some(Usage::new(*input_tokens, *output_tokens)),
            StreamEvent::Stop { reason } => reply.assistant.raw_stop_reason = Some(reason.clone()),
        }
    }

    /// Ends the streaming reply, or reports one that streamed nothing.
    fn end_reply(&mut self, stop_reason: &'static str, error: Option<&str>, sink: Sink) {
        let streamed = self.reply.is_some();
        let mut reply = self
            .reply
            .take()
            .unwrap_or_else(|| Streaming::new(&self.source));
        // A reply a provider error broke off keeps its last block open, as
        // upstream's does.
        if stop_reason != "error" {
            reply.close(sink);
        }
        let assistant = &mut reply.assistant;
        assistant.stop_reason = stop_reason;
        assistant.error_message = error.map(str::to_owned);
        assistant.duration_ms = self
            .round
            .as_ref()
            .map(|round| millis(round.started.elapsed()));
        assistant.thinking_level = Some(self.source.thinking_level.clone());
        let message = Message::Assistant(reply.assistant);
        if !streamed {
            sink(Event::MessageStart { message: &message });
        }
        sink(Event::MessageEnd { message: &message });
        self.messages.push(message);
        if let Some(round) = &mut self.round {
            round.reply = Some(self.messages.len() - 1);
        }
    }

    fn tool_output(
        &mut self,
        call: &ChatToolCall,
        content: Vec<Content>,
        is_error: bool,
        duration_ms: Option<u64>,
        sink: Sink,
    ) {
        self.tools.retain(|open| open.id != call.id);
        sink(Event::ToolExecutionEnd {
            tool_call_id: &call.id,
            tool_name: &call.name,
            result: ExecutionResult {
                content: &content,
                details: None,
            },
            is_error,
            duration_ms,
        });
        self.add(
            Message::ToolResult {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                content,
                is_error,
                duration_ms,
                timestamp: Some(now()),
            },
            sink,
        );
    }

    fn end_compaction(&mut self, result: Result<&CompactionRecord, &String>, sink: Sink) {
        let overflow = matches!(self.compaction, CompactionPhase::Running { overflow: true });
        sink(Event::CompactionEnd {
            reason: self.compaction_reason(),
            result: result.ok().map(Compaction::from),
            aborted: false,
            // After an overflow, the run asks again with the smaller context.
            will_retry: overflow && result.is_ok(),
            error_message: result.err().map(String::as_str),
        });
        self.compaction = CompactionPhase::None;
    }
}

impl Streaming {
    fn new(source: &Source) -> Self {
        Self {
            assistant: Assistant {
                api: Some(source.api.clone()),
                provider: Some(source.provider.clone()),
                model: Some(source.model.clone()),
                usage: Some(Usage::default()),
                stop_reason: "pending",
                timestamp: Some(now()),
                ..Assistant::default()
            },
            open: None,
        }
    }

    fn update(&self, event: AssistantEvent<'_>, sink: Sink) {
        sink(Event::MessageUpdate {
            usage: self.assistant.usage.unwrap_or_default(),
            assistant_message_event: event,
        });
    }

    fn delta(&mut self, block: Block, delta: &str, sink: Sink) {
        let open = self.open.filter(|index| {
            self.assistant.content[*index]
                .streamed()
                .map(|(kind, _)| kind)
                == Some(block)
        });
        let index = match open {
            Some(index) => index,
            None => {
                self.close(sink);
                self.assistant.content.push(block.open());
                let index = self.assistant.content.len() - 1;
                self.open = Some(index);
                self.update(block.start(index), sink);
                index
            }
        };
        if let Content::Text { text } | Content::Thinking { thinking: text } =
            &mut self.assistant.content[index]
        {
            text.push_str(delta);
        }
        self.update(block.delta(index, delta), sink);
    }

    /// Ends the block taking deltas with its whole text. A tool call
    /// ends here too: upstream's streaming parser ends a tool call with
    /// the reply's finish, after the final usage chunk, so its
    /// `toolcall_end` carries the accounted usage.
    fn close(&mut self, sink: Sink) {
        let Some(index) = self.open.take() else {
            return;
        };
        if let Some((block, text)) = self.assistant.content[index].streamed() {
            self.update(block.end(index, text), sink);
        } else if let Content::ToolCall { .. } = &self.assistant.content[index] {
            self.update(
                AssistantEvent::ToolcallEnd {
                    content_index: index,
                    tool_call: &self.assistant.content[index],
                },
                sink,
            );
        }
    }

    /// Tool calls arrive whole: their start and their arguments; their end
    /// comes with the reply's finish, like a text block's.
    fn tool_call(&mut self, id: &str, name: &str, arguments: &str, sink: Sink) {
        self.close(sink);
        let index = self.assistant.content.len();
        self.assistant.content.push(Content::ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments: parse_arguments(arguments),
        });
        self.update(
            AssistantEvent::ToolcallStart {
                content_index: index,
                id,
                tool_name: name,
            },
            sink,
        );
        self.update(
            AssistantEvent::ToolcallDelta {
                content_index: index,
                delta: arguments,
            },
            sink,
        );
        // The call stays open: `close` ends it with the reply's finish.
        self.open = Some(index);
    }
}

/// Upstream's stop reason for a reply. One cut off at a token limit is
/// `length`, with or without tool calls (its calls get error results instead
/// of running). Otherwise a reply with tool calls is `toolUse`, and any other
/// a normal stop. The provider's reason stays in `rawStopReason`.
fn stop_reason(raw: Option<&str>, tool_calls: bool) -> &'static str {
    match raw {
        Some(raw) if noel_ai::is_output_limit_stop(raw) => "length",
        _ if tool_calls => "toolUse",
        _ => "stop",
    }
}

/// Tool-call arguments as JSON; arguments that do not parse read as `{}`,
/// as upstream's streaming parser gives them.
fn parse_arguments(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::Object(Default::default()))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(millis)
        .unwrap_or_default()
}

#[cfg(test)]
mod recorder_tests {
    use super::*;

    /// #143: two tools running at once each end, in order, when the run
    /// stops; one slot used to keep only the last.
    #[test]
    fn a_stop_ends_every_open_tool() {
        let mut ended = Vec::new();
        let mut sink = |event: Event<'_>| {
            if let Event::ToolExecutionEnd {
                tool_call_id,
                is_error,
                ..
            } = event
            {
                ended.push((tool_call_id.to_owned(), is_error));
            }
        };
        let source = Source {
            api: ProviderApi::Faux,
            provider: "faux".into(),
            model: "script".into(),
            thinking_level: "off".into(),
        };
        let mut recorder = Recorder::start("r1".into(), source, &mut sink);
        recorder.call(Some(Prompt::Initial));
        let queue = Queue::default();
        recorder.record(&TurnEvent::RoundStarted, &queue, &mut sink);
        for id in ["c1", "c2"] {
            let call = ChatToolCall {
                id: id.into(),
                name: "bash".into(),
                arguments: "{}".into(),
            };
            recorder.record(&TurnEvent::ToolStarted { call }, &queue, &mut sink);
        }
        recorder.finish(&Outcome::Aborted, &mut sink);
        assert_eq!(ended, [("c1".to_owned(), true), ("c2".to_owned(), true)]);
    }
}
