//! A tool that ends the run: upstream's `control: { terminate: true }`,
//! through an in-process tool and the engine's plugin-tool host.

mod common;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use common::{options_with, Scripted, ScriptedReply};
use noel_durable::{Harness, Input, InputId, Tool, ToolContext, ToolRegistry, ToolResult};
use serde_json::{json, Value};

/// Upstream's `submit_plan`: commits the plan, and ends the run.
struct SubmitPlan {
    plans: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Tool for SubmitPlan {
    fn name(&self) -> &str {
        "submit_plan"
    }
    fn description(&self) -> &str {
        "Submit the plan as a list of steps."
    }
    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }
    fn replay_safe(&self) -> bool {
        true
    }

    fn execute<'a>(
        &'a self,
        context: ToolContext<'a>,
    ) -> Pin<Box<dyn Future<Output = ToolResult> + Send + 'a>> {
        Box::pin(async move {
            self.plans.lock().unwrap().push(
                context.arguments["steps"]
                    .clone()
                    .as_array()
                    .map_or_else(Vec::new, |steps| {
                        steps
                            .iter()
                            .filter_map(|step| step.as_str().map(str::to_owned))
                            .collect()
                    }),
            );
            ToolResult::terminate("Plan submitted.")
        })
    }
}

/// The run ends on the round whose every result asked to: no second model
/// request is made, though the script has one ready, and the run settles
/// done, with the tool's result as the round's last entry.
#[tokio::test]
async fn a_tool_that_terminates_ends_the_run_without_another_model_request() {
    let plans = Arc::new(Mutex::new(Vec::new()));
    let tool = Arc::new(SubmitPlan {
        plans: plans.clone(),
    });
    let script = Arc::new(Scripted::default());
    {
        let mut replies = script.replies.lock().unwrap();
        // The request a terminated run never makes; `Scripted` would answer
        // it, so its being left unconsumed is the proof.
        replies.push(ScriptedReply::Events(Scripted::text(
            "Implementing step 1.",
        )));
        replies.push(ScriptedReply::Events(Scripted::tool_call(
            "submit_plan",
            json!({"steps": ["Read PORT from the environment", "Default to 3000"]}),
        )));
    }
    let harness = Harness::in_memory(options_with(script.clone(), ToolRegistry::new().with(tool)))
        .await
        .expect("open");

    let mut conversation = harness.conversation();
    let submission = conversation
        .submit(Input::prompt("Make the port configurable."), InputId::Fresh)
        .await
        .expect("submit");
    let settled = submission.wait().await;
    assert!(
        settled.is_done(),
        "the run ends completed, not failed: {settled:?}"
    );

    let requests = script.requests.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        1,
        "no second model request after the round that asked to end the run"
    );
    assert_eq!(
        *plans.lock().unwrap(),
        vec![vec![
            "Read PORT from the environment".to_owned(),
            "Default to 3000".to_owned(),
        ]],
        "the tool ran once and kept the plan"
    );
    // The reply the script held for a second request is still there.
    assert_eq!(script.replies.lock().unwrap().len(), 1);
}
