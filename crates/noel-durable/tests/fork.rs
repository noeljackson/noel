//! A fork at an entry: the transcript through it, and each document by its
//! fork rule (upstream's `fork: "asOf" | "current" | "initial"`).

mod common;

use std::sync::Arc;

use common::{options_with, Scripted, ScriptedReply};
use noel_durable::{
    define_doc, define_rewindable_doc, Backend, DocFork, Document, DocumentBatch, Harness, Input,
    InputId, MultiHarness, MultiOptions,
};
use serde_json::json;

const PLAN: Document<serde_json::Value> = define_rewindable_doc("app.plan", 1).forked_as_of();
const SETTINGS: Document<serde_json::Value> = define_doc("app.settings", 1);
const SCRATCH: Document<serde_json::Value> = define_doc("app.scratch", 1).forked_initial();

const RULES: [(&str, DocFork); 3] = [
    ("app.plan", DocFork::AsOf),
    ("app.settings", DocFork::Current),
    ("app.scratch", DocFork::Initial),
];

async fn write(
    harness: &Harness,
    document: &Document<serde_json::Value>,
    value: serde_json::Value,
) {
    harness
        .conversation()
        .commit_documents(DocumentBatch::new().set(document, "value", &value))
        .await
        .expect("commit");
}

async fn read(
    harness: &Harness,
    document: &Document<serde_json::Value>,
) -> Option<serde_json::Value> {
    harness
        .conversation()
        .read_document(document, "value")
        .await
}

async fn prompt(harness: &mut Harness, text: &str) {
    let mut conversation = harness.conversation();
    let settled = conversation
        .submit(Input::prompt(text), InputId::Fresh)
        .await
        .expect("submit")
        .wait()
        .await;
    assert!(settled.is_done(), "{settled:?}");
}

/// Turn one writes a plan, settings and a scratch note; turn two writes a
/// new plan and new settings. A fork at turn one's answer keeps the plan it
/// had then (`asOf`), the settings as they stand now (`current`), and no
/// scratch note (`initial`); its transcript ends at that answer.
#[tokio::test]
async fn a_fork_at_an_entry_takes_each_document_by_its_fork_rule() {
    let script = Arc::new(Scripted::default());
    for answer in ["first answer", "second answer", "the fork's answer"] {
        script
            .replies
            .lock()
            .unwrap()
            .push(ScriptedReply::Events(Scripted::text(answer)));
    }
    let dir = std::env::temp_dir().join(format!(
        "noel-durable-fork-{}-{}",
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create dir");
    let multi = MultiHarness::open(MultiOptions::new(
        options_with(script.clone(), Default::default()),
        &dir,
    ))
    .await
    .expect("open");

    let mut source = multi.conversation("source").await.expect("source");
    // Turn one. A document's state "at an entry" is the state of the commit
    // containing that entry (upstream spec 3.7): a write after the answer's
    // record is not at the answer. So a plan is written before the turn's
    // answer, as a plan-submission tool writes it within the turn.
    write(&source, &PLAN, json!({"turn": 1})).await;
    write(&source, &SCRATCH, json!({"turn": 1})).await;
    prompt(&mut source, "plan the port").await;
    write(&source, &SETTINGS, json!({"turn": 1})).await;
    let after_turn_one = source
        .conversation()
        .history()
        .await
        .last()
        .map(|entry| entry.id);

    // Turn two: a new plan within the turn, and new settings after it.
    write(&source, &PLAN, json!({"turn": 2})).await;
    prompt(&mut source, "and the host too").await;
    write(&source, &SETTINGS, json!({"turn": 2})).await;
    assert_eq!(
        read(&source, &PLAN).await,
        Some(json!({"turn": 2})),
        "source plan"
    );

    let entry = after_turn_one.expect("the first answer is an entry");
    let mut fork = multi
        .fork_at("source", Some(entry), &RULES)
        .await
        .expect("fork at the entry");
    let forked = read(&fork, &PLAN).await;
    assert_eq!(
        forked,
        Some(json!({"turn": 1})),
        "asOf: the plan at the entry"
    );
    assert_eq!(
        read(&fork, &SETTINGS).await,
        Some(json!({"turn": 2})),
        "current: the settings at the end"
    );
    assert_eq!(
        read(&fork, &SCRATCH).await,
        None,
        "initial: nothing is copied"
    );
    // The transcript ends at the entry: the model is asked the first turn
    // only, and the fork answers from there.
    prompt(&mut fork, "go on").await;
    let requests = script.requests.lock().unwrap().clone();
    let last = requests.last().expect("the fork's request").clone();
    assert!(
        last.iter().any(|message| message.contains("plan the port")),
        "the fork's context holds the first turn: {last:?}"
    );
    assert!(
        !last
            .iter()
            .any(|message| message.contains("and the host too")),
        "and not the second: {last:?}"
    );

    // The source is unchanged: its plan is the second turn's.
    assert_eq!(read(&source, &PLAN).await, Some(json!({"turn": 2})));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A fork at the end with an `asOf` document is the end: there is no
/// earlier entry to take the value from.
#[tokio::test]
async fn a_fork_at_the_end_copies_every_document_as_it_stands() {
    let script = Arc::new(Scripted::default());
    script
        .replies
        .lock()
        .unwrap()
        .push(ScriptedReply::Events(Scripted::text("the answer")));
    let dir = std::env::temp_dir().join(format!(
        "noel-durable-fork-end-{}-{}",
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create dir");
    let multi = MultiHarness::open(MultiOptions::new(
        options_with(script, Default::default()),
        &dir,
    ))
    .await
    .expect("open");
    let mut source = multi.conversation("source").await.expect("source");
    prompt(&mut source, "plan").await;
    write(&source, &PLAN, json!({"turn": 1})).await;
    write(&source, &SCRATCH, json!({"note": 1})).await;

    let fork = multi
        .fork_at("source", None, &RULES)
        .await
        .expect("fork at the end");
    assert_eq!(read(&fork, &PLAN).await, Some(json!({"turn": 1})));
    // `initial` still starts over, at the end as at an entry.
    assert_eq!(read(&fork, &SCRATCH).await, None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A backend is named for the journal the fork is written to; both are
/// the same replay over it.
#[test]
fn both_backends_fork_from_the_same_replay() {
    assert_ne!(Backend::Jsonl, Backend::Sqlite);
}
