//! Embedder-defined durable documents (slice 8).

use std::marker::PhantomData;

use noel_core::DurableDocumentWrite;
use serde_json::Value;

/// What a fork of the conversation makes of the document (upstream `fork`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocFork {
    /// The value the parent had at the entry the fork is made at: a fork of
    /// a planning conversation keeps the plan it had then (upstream
    /// `fork: "asOf"`, which requires a rewindable history).
    AsOf,
    /// The parent's value when the fork is made, whatever entry it is made
    /// at (upstream `fork: "current"`).
    Current,
    /// Nothing is copied: the document starts over in the fork, from its
    /// first write there (upstream `fork: "initial"`).
    Initial,
}

/// A named typed document. Values are JSON on disk and keys are strings.
pub struct Document<T> {
    pub name: &'static str,
    pub version: u32,
    pub history: noel_core::DocumentHistory,
    pub fork: DocFork,
    _marker: PhantomData<fn() -> T>,
}

impl<T> Document<T> {
    /// The document with its fork rule. `as_of` needs a rewindable history
    /// (there is no past to take the value from otherwise), so it sets one.
    pub const fn forked_as_of(mut self) -> Self {
        self.history = noel_core::DocumentHistory::Rewindable;
        self.fork = DocFork::AsOf;
        self
    }

    /// The document that starts over in a fork.
    pub const fn forked_initial(mut self) -> Self {
        self.fork = DocFork::Initial;
        self
    }
}

impl<T> Copy for Document<T> {}
impl<T> Clone for Document<T> {
    fn clone(&self) -> Self {
        *self
    }
}

/// A document that keeps only its current state.
pub const fn define_doc<T>(name: &'static str, version: u32) -> Document<T> {
    Document {
        name,
        version,
        history: noel_core::DocumentHistory::Latest,
        fork: DocFork::Current,
        _marker: PhantomData,
    }
}

/// A document whose past stays addressable: read as of the latest rewind
/// or undo, as upstream's `history: "rewindable"` documents are (the plan
/// of a plan mode is the example).
pub const fn define_rewindable_doc<T>(name: &'static str, version: u32) -> Document<T> {
    Document {
        name,
        version,
        history: noel_core::DocumentHistory::Rewindable,
        fork: DocFork::Current,
        _marker: PhantomData,
    }
}

/// A document batch is kept in memory until `commit_documents`, so callers
/// can derive several writes and persist them in one journal record.
#[derive(Debug, Clone, Default)]
pub struct DocumentBatch {
    pub(crate) writes: Vec<DurableDocumentWrite>,
}

impl DocumentBatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set<T: serde::Serialize>(
        mut self,
        document: &Document<T>,
        key: impl Into<String>,
        value: &T,
    ) -> Self {
        self.writes.push(DurableDocumentWrite {
            document: document.name.to_owned(),
            key: key.into(),
            value: Some(serde_json::to_value(value).unwrap_or(Value::Null)),
        });
        self
    }

    pub fn delete<T>(mut self, document: &Document<T>, key: impl Into<String>) -> Self {
        self.writes.push(DurableDocumentWrite {
            document: document.name.to_owned(),
            key: key.into(),
            value: None,
        });
        self
    }

    pub fn is_empty(&self) -> bool {
        self.writes.is_empty()
    }
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(value: Option<Value>) -> Option<T> {
    serde_json::from_value(value?).ok()
}
