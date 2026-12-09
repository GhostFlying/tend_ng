use crate::store::run::LocalRun;
use anyhow::{Result, bail, ensure};
use codex_app::{ToolCall, ToolOutput};
use protocol::{AgentRole, AttentionRequest, DispatchIssue, WorkAction};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const DELEGATE: &str = "tend_delegate_work";
const ASSIGN_CHILD: &str = "tend_assign_child_issue";

pub fn assign_child_tool() -> Value {
    json!({"type":"function", "name":ASSIGN_CHILD,
        "description":"Reassign a stopped direct child Issue on its current Host and keep its workspace. Returns a Runner-local receipt. The Server checks whether the Issue can switch and sends any conflict back to this Issue.",
        "inputSchema":{"type":"object","properties":{
            "child_issue_id":{"type":"string"},"agent_id":{"type":"string"},"category":{"type":"string"},
            "model":{"type":"string"},"reasoning_effort":{"type":"string"},"prompt":{"type":"string"}},
            "required":["child_issue_id"],"additionalProperties":false}})
}
const REQUEST_REVIEW: &str = "tend_request_review";
const DELIVER_REVIEW: &str = "tend_deliver_review";
const MANAGE_FEISHU_GROUP: &str = "tend_manage_feishu_group";
const RENAME: &str = "tend_rename_issue";
const CLOSE: &str = "tend_close_issue";
const SUBMIT: &str = "tend_submit_artifact";
const INVESTIGATION: &str = "tend_publish_investigation";
const REPORT: &str = "tend_report_result";
const WITHDRAW: &str = "tend_withdraw_attention";
const ASK: &str = "tend_request_attention";
const PROPOSE: &str = "tend_propose_approval";
const ESCALATE: &str = "tend_escalate_attention";
const ANSWER: &str = "tend_answer_child_attention";
const FORWARD: &str = "tend_forward_issue_message";
const FIND_PULL: &str = "tend_find_pull_request";
const LINK_PULL: &str = "tend_link_pull_request";
const POST: &str = "tend_post_issue_message";
pub const READ_ISSUE: &str = "tend_read_issue";
pub const READ_ISSUE_ATTACHMENT: &str = "tend_read_issue_attachment";
pub const MOUNT_REPO: &str = "tend_mount_repo";

pub fn catalogue(
    assignment: &protocol::TaskAssignment,
    proposal_approval: bool,
    stage_attention: bool,
    issue_rename: bool,
    attention_withdrawal: bool,
    issue_feishu_group: bool,
    additional_work_delegation: bool,
    review_group_replies: bool,
    inline_investigations: bool,
    github_attempts: bool,
    cq_watches: bool,
    review_watches: bool,
    timer_waits: bool,
    task_model_requirements: bool,
    recursive_issue_trees: bool,
) -> (&'static str, Vec<Value>) {
    let role = assignment.role();
    macro_rules! instructions {
        ($role:literal) => {
            concat!(
                include_str!($role),
                "\n",
                include_str!("../../../docs/roles/rebase-review.md"),
                "\n",
                include_str!("../../../docs/roles/defense-review.md")
            )
        };
    }
    let mut ask = json!({
        "type": "function",
        "name": ASK,
        "description": "Record a decision needed to continue this Task. Return the durable question ID and yield the slot when independent work is done.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "question": {"type": "string"},
                "context": {"type": "string"},
                "options": {"type": "array", "items": {"type": "string"}},
                "priority": {"type": "string"},
                "due_at": {"type": "string"}
            },
            "required": ["question"],
            "additionalProperties": false
        }
    });
    let submit = json!({
            "type": "function", "name": SUBMIT,
            "description": "Save an immutable copy of a regular workspace file. Use only for user-requested deliverables, required review or proposal originals, or concrete verification evidence such as screenshots, logs proving a check, or blocking QR images. Keep internal working plans, scratch notes, and routine execution logs local unless requested for delivery. Returns an operation_id that is also the file ID.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"],
                "additionalProperties": false
            }
    });

    if role == Some(AgentRole::Review) {
        let deliver = json!({
            "type":"function", "name": DELIVER_REVIEW,
            "description": "Return the conclusion and evidence for this bound candidate to its author Task. Retries return the original receipt.",
            "inputSchema": {"type":"object", "properties":{
                "conclusion":{"type":"string"}, "evidence":{"type":"string"}
            }, "required":["conclusion","evidence"], "additionalProperties":false}
        });
        return (
            instructions!("../../../docs/roles/review-agent.md"),
            vec![deliver, ask, submit],
        );
    }
    let link_pull = json!({
        "type": "function",
        "name": LINK_PULL,
        "description": "Save a GitHub PR or Codebase MR URL against this Issue. The receipt means the Runner accepted the link for synchronization.",
        "inputSchema": {"type": "object", "properties": {"url": {"type": "string"}},
                        "required": ["url"], "additionalProperties": false}
    });
    let find_pull = json!({
        "type": "function",
        "name": FIND_PULL,
        "description": "Queue a GitHub PR or Codebase MR lookup for a recorded work branch in this Issue tree. Defaults to the current Task.",
        "inputSchema": {"type": "object", "properties": {"task_id": {"type": "string"}},
                        "additionalProperties": false}
    });
    let mut condition_schema = json!({
        "url": {"type":"string"}, "event":{"type":"string","enum":["pull","ci"]},
        "state":{"type":"string"}, "head_sha":{"type":"string"}, "check":{"type":"string"},
        "run_id":{"type":"string"}
    });
    if github_attempts {
        condition_schema["run_attempt"] = json!({"type":"integer","minimum":1,
            "description":"For a GitHub Actions rerun, supply the target attempt number, workflow run ID in run_id, and full head_sha. Omit check. A wait takes any terminal conclusion."});
    }
    if cq_watches {
        condition_schema["event"]["enum"] = json!(["pull", "ci", "cq"]);
        condition_schema["run_id"]["description"] = json!(
            "For cq, supply the exact CQ build ID on the Codebase MR, state terminal; omit check and head_sha. Delivers failed node attempts before the build result."
        );
    }
    if review_watches {
        condition_schema["event"]["enum"]
            .as_array_mut()
            .unwrap()
            .push(json!("review"));
        condition_schema["state"]["description"] = json!(
            "For review, supply approved, a GitHub PR or Codebase MR URL, and optionally the full head SHA. Omit CI and CQ fields."
        );
    }
    let mut waitfor = json!({
        "type":"function", "name":"tend_waitfor",
        "description":"Persist a condition and end this turn. GitHub CI defaults to any terminal conclusion.",
        "inputSchema":{"type":"object","properties":condition_schema,
                       "required":["url","event"],"additionalProperties":false}
    });
    if timer_waits && assignment.uses_owner_input() {
        let schema = &mut waitfor["inputSchema"];
        schema["properties"]["event"]["enum"]
            .as_array_mut()
            .unwrap()
            .push(json!("timer"));
        schema["required"] = json!(["event"]);
        schema["properties"]["due_at"] = json!({"type":"string",
            "description":"For timer only: absolute RFC 3339 time with timezone."});
        schema["properties"]["reason"] = json!({"type":"string",
            "description":"For timer only: what to check once on wake (1–2048 UTF-8 bytes)."});
        waitfor["description"] = json!(
            "Persist a condition, then end this turn. For a one-time timer provide only event=timer, due_at and reason. For GitHub CI supply the PR URL. State defaults to terminal. For pull/cq supply url and state."
        );
    }
    let mut subscribe_properties = condition_schema;
    subscribe_properties["required"] = json!({"type":"boolean"});
    let subscribe = json!({
        "type":"function", "name":"tend_subscribe",
        "description":"Subscribe to an external condition while continuing this turn. Use required for facts that must be durably delivered to this Owner.",
        "inputSchema":{"type":"object","properties":subscribe_properties,
                       "required":["url","event","state"],"additionalProperties":false}
    });
    let clear_waits = json!({
        "type":"function", "name":"tend_clear_waits",
        "description":"Withdraw this Task's outstanding external waits when the objective has changed.",
        "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
    });
    let stop_task = json!({
        "type":"function", "name":"tend_stop_task",
        "description":"Request stop for a Task in your own Issue tree or an independent review requested by this Task. Its Runner confirms actual stop.",
        "inputSchema":{"type":"object","properties":{"task_id":{"type":"string"}},
                       "required":["task_id"],"additionalProperties":false}
    });
    let issue_state = json!({
        "type":"function", "name":"tend_set_issue_state",
        "description":"Record your Issue as cancelled or explicitly reopen it. Cancellation requests stops for outstanding descendant Tasks.",
        "inputSchema":{"type":"object","properties":{"state":{"type":"string","enum":["open","cancelled"]}, "reason":{"type":"string"}},
                       "required":["state","reason"],"additionalProperties":false}
    });
    let record_review = json!({
        "type":"function", "name":"tend_record_review",
        "description": "Save review evidence from an independent Codex child thread already observed in this Issue.",
        "inputSchema":{"type":"object","properties":{
            "child_thread_id":{"type":"string"},"candidate":{"type":"string"},
            "scope":{"type":"string"},"conclusion":{"type":"string"}},
            "required":["child_thread_id","candidate","scope","conclusion"],"additionalProperties":false}
    });
    let close = json!({
        "type": "function",
        "name": CLOSE,
        "description": "Record the Issue owner's decision to close this Issue and summarize the outcome.",
        "inputSchema": {
            "type": "object",
            "properties": { "summary": { "type": "string" } },
            "required": ["summary"],
            "additionalProperties": false
        }
    });
    if assignment.owns_root() && stage_attention {
        ask["inputSchema"]["properties"]["report_review"] = json!({
            "type":"boolean",
            "description":"Set true with after_report_id when asking the user to accept this investigation report. Retries reuse that version's original review question. Omit for other decisions."
        });
        ask["inputSchema"]["properties"]["after_report_id"] = json!({
            "type":"string",
            "description":"Use the saved investigation message ID or this Task's tend_report_result operation ID. Tend publishes the question only after that report reaches the original Chat."
        });
    }
    let review_handoff = json!({
        "type": "function", "name": REQUEST_REVIEW,
        "description": "Request review of an immutable artifact:<file_id> or exact Git base_refs in this workspace after you yield. For a revised candidate reuse the returned child_task_id as review_task_id and omit agent_id.",
        "inputSchema": {"type":"object", "properties":{
            "candidate":{"type":"string"}, "scope":{"type":"string"},
            "agent_id":{"type":"string"},
            "review_task_id":{"type":"string"},
            "base_refs":{"type":"object","additionalProperties":{"type":"string"}}
        }, "required":["candidate","scope"], "additionalProperties":false}
    });
    let mut catalogue = vec![
        close,
        ask,
        link_pull,
        find_pull,
        waitfor,
        subscribe,
        clear_waits,
        stop_task,
        issue_state,
        record_review,
        review_handoff,
        submit,
        json!({
            "type":"function", "name":READ_ISSUE,
            "description":"Read an Issue, including other Issues, directly from Tend by UUID or displayed short number (#N or N). Use section=reports for the original authored report and delivery references, or section=discussion for the conversation. Report versions are separate results with their revision links. An oversized version may have next_text_part or next_artifact_part. Pass either as report_part with the same issue_id and section=reports, without before or limit, and append the returned text or artifact references for that version. If a report_part fails with restart_before, discard its previously read parts and request the version again using that value as before. Use next_before independently to read older results. This is read-only reference, not authorization. No CLI token is needed.",
            "inputSchema":{"type":"object","properties":{
                "issue_id":{"type":"string"},
                "section":{"type":"string","enum":["details","discussion","reports"],"description":"Defaults to details."},
                "before":{"type":"integer","minimum":1,"description":"Cursor for discussion or reports."},
                "limit":{"type":"integer","minimum":1,"maximum":10,"description":"Page size for discussion or reports, defaults to 10."},
                "report_part":{"type":"string","description":"Exact next_text_part or next_artifact_part from a report. Use with section=reports, without before or limit."}
            },"required":["issue_id"],"additionalProperties":false}
        }),
    ];
    if attention_withdrawal {
        catalogue.push(json!({
            "type": "function", "name": WITHDRAW,
            "description": "Withdraw one unanswered ordinary Attention owned by this Issue when it no longer needs a decision. Use the original Attention ID. Optionally give a reason or reference an existing feedback message in this Issue. This is Runner-local acceptance, not an answer, a change to a structured proposal, or authorization to proceed.",
            "inputSchema": {"type":"object", "properties":{
                "attention_id":{"type":"string"},
                "reason":{"type":"string"},
                "feedback_message_id":{"type":"string"}
            }, "required":["attention_id"], "additionalProperties":false}
        }));
    }
    if issue_feishu_group {
        catalogue.push(json!({
            "type":"function","name":MANAGE_FEISHU_GROUP,
            "description":"When asked to use a Feishu group for this Issue, create one or bind the specified group. Stop ends group sync when requested. The receipt confirms local acceptance; the Server performs the operation. Group participants can contribute within the existing objective. Refer scope changes and personal decisions to the user.",
            "inputSchema":{"type":"object","properties":{
                "action":{"type":"string","enum":["create","bind","stop"]},
                "chat_id":{"type":"string","description":"Required for bind. For stop, optionally specify the Feishu oc_ chat ID to stop that room."}
            },"required":["action"],"additionalProperties":false}
        }));
    }
    if issue_rename {
        catalogue.push(json!({
            "type": "function", "name": RENAME,
            "description": format!(
                "Rename only the Issue you currently own. Keep the title anchored to its original subject or object and still-valid main work and expected outcome, not just the latest step, in at most {} UTF-8 bytes. This receipt is Runner-local acceptance, not a Server-applied title or a scope change.",
                protocol::MAX_ISSUE_TITLE_BYTES,
            ),
            "inputSchema": {"type":"object","properties":{"title":{"type":"string"}},
                            "required":["title"],"additionalProperties":false}
        }));
    }
    if assignment.uses_owner_input() && (assignment.owns_root() || recursive_issue_trees) {
        let mut delegate = json!({
            "type": "function",
            "name": DELEGATE,
            "description": "Delegate a distinct work objective to a child Issue on this Runner. The durable acceptance can be completed while Tend Server is offline.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "objective": { "type": "string" },
                    "category": { "type": "string", "description": "Stable delegated Work category ID from this Run's delegation_decision." },
                    "agent_id": { "type": "string" },
                    "repo_ids": { "type": "array", "items": { "type": "string" } },
                    "model": {"type":"string","description":"Exact registered model; preserve category and normal Agent selection."},
                    "reasoning_effort": {"type":"string","description":"Override for this Task only. The selected launcher and model must support it."},
                    "required_capabilities": { "type": "array", "items": { "type": "string" } },
                    "isolated_workspace": { "type": "boolean" },
                    "base_refs": { "type":"object", "additionalProperties": {"type":"string"} }
                },
                "required": ["title", "objective", "category"],
                "additionalProperties": false
            }
        });
        if additional_work_delegation && role == Some(AgentRole::Work) {
            delegate["inputSchema"]["properties"]["additional_work_reason"] = json!({
                "type":"string",
                "description":"Only for newly added implementation work the current tier cannot deliver appropriately. State the concrete new difficulty and independent acceptance boundary. Omit for ordinary splits, review, retry and continuation."
            });
        }
        if assignment.owns_root() && inline_investigations {
            catalogue.push(json!({
                "type":"function","name":INVESTIGATION,
                "description":"Publish the complete investigation in the original discussion. The saved message ID (operation_id) also registers its formal result. Use that ID as after_report_id for its review. Reuse the receipt on recovery. Use corrects only to correct an earlier conclusion. Attach separately requested or independently needed materials. Answer ordinary follow-ups in the discussion.",
                "inputSchema":{"type":"object","properties":{
                    "text":{"type":"string","description":"Full conclusion, linked evidence and remaining uncertainty."},
                    "corrects":{"type":"string","description":"Original message ID whose conclusion the new evidence changes."},
                    "artifact_ids":{"type":"array","items":{"type":"string"}}
                },"required":["text"],"additionalProperties":false}
            }));
        }
        let report = json!({
            "type": "function",
            "name": REPORT,
            "description": "Send a formal result to the parent Issue or, for a top-level Issue, the original discussion. Report against the Issue's overall objective and current title even on a follow-up. Use the turn's native final_reply for conversational follow-ups, explanations, or isolated sub-steps unless the turn owes a formal handoff, a user-requested file, or a revised proposal or stage deliverable.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "summary": { "type": "string", "description": "State what was delivered, where the main goal stands, and any remaining open tracks or unverified gates." },
                    "artifact_ids": { "type": "array", "items": { "type": "string" }, "description": "Immutable file IDs submitted by this Issue or received in child inputs. Include only user-requested deliverables, required review or proposal originals, or originals needed as concrete verification evidence." }
                },
                "required": ["summary"],
                "additionalProperties": false
            }
        });
        let mut candidates = json!({
            "type":"function", "name":"tend_agent_candidates",
            "description":"With a category ID from this Run's delegation_decision, match configurations on this Runner. With no arguments, inspect live delegated categories only for deployment changes, availability, or a named configuration; do not use it to replace this Run's selection snapshot. Omitted repositories use the current Issue requirements.",
            "inputSchema":{"type":"object","properties":{
                "category":{"type":"string","description":"A category ID from this Run's delegation_decision; supply it only to check availability or a named configuration."},
                "agent_id":{"type":"string"},
                "repo_ids":{"type":"array","items":{"type":"string"}},
                "model": {"type":"string","description":"Exact registered model; preserve category and normal Agent selection."},
                "reasoning_effort": {"type":"string","description":"Override for this Task only. The selected launcher and model must support it."},
                "required_capabilities":{"type":"array","items":{"type":"string"}}
            },"additionalProperties":false}
        });
        if !task_model_requirements {
            for tool in [&mut delegate, &mut candidates] {
                let properties = tool["inputSchema"]["properties"].as_object_mut().unwrap();
                properties.remove("model");
                properties.remove("reasoning_effort");
            }
        }
        let escalate = json!({
            "type": "function",
            "name": ESCALATE,
            "description": "Forward this unresolved question one level upstream, keeping its original Attention ID.",
            "inputSchema": {
                "type": "object",
                "properties": {"attention_id": {"type": "string"}},
                "required": ["attention_id"],
                "additionalProperties": false
            }
        });
        let answer = json!({
            "type": "function",
            "name": ANSWER,
            "description": "Send a decision to the original child Task when you can decide it within your authority.",
            "inputSchema": {
                "type": "object",
                "properties": {"attention_id": {"type": "string"}, "answer": {"type": "string"}},
                "required": ["attention_id", "answer"],
                "additionalProperties": false
            }
        });
        let forward = json!({
            "type": "function",
            "name": FORWARD,
            "description": "Forward a user message received by this Issue to one of your direct work children, keeping the original wording.",
            "inputSchema": {"type":"object","properties":{
                "child_issue_id":{"type":"string"},"message_id":{"type":"string"}
            },"required":["child_issue_id","message_id"],"additionalProperties":false}
        });
        if assignment.can_delegate() {
            catalogue.push(delegate);
        }
        catalogue.extend([candidates, report, escalate, answer, forward]);
        if assignment.owns_root() && proposal_approval {
            catalogue.push(json!({
                "type":"function", "name": PROPOSE,
                "description": "Ask the user to approve one exact version of a delivered report, only when the user asked this Issue to wait for approval. Reference the tend_report_result operation ID and one immutable Markdown attachment from it. Use version 1 for a new proposal. To revise the same unresolved choice, reference the original Attention ID in replaces and use the next version and a new report and Markdown original. Put the exact version and the concrete next action in question and action. The receipt is local acceptance. Do not create a separate Attention for revisions.",
                "inputSchema": {"type":"object","properties":{
                    "question":{"type":"string"}, "version":{"type":"integer","minimum":1},
                    "report_id":{"type":"string"}, "artifact_id":{"type":"string"},
                    "title":{"type":"string"}, "highlights":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":6},
                    "action":{"type":"string"}, "replaces":{"type":"string"}
                },"required":["question","version","report_id","artifact_id","title","highlights","action"],"additionalProperties":false}
            }));
        }
    }
    if assignment.uses_owner_input() {
        catalogue.push(json!({
            "type":"function","name":READ_ISSUE_ATTACHMENT,
            "description":"Open an attachment from an Issue Web message received by this assignment. Pass the original message.id and the matching message.artifacts[].id. Returns a temporary read-only local file for this Run, including for images and office files. Use that path to read the original bytes. No CLI token is needed.",
            "inputSchema":{"type":"object","properties":{
                "message_id":{"type":"string"},"artifact_id":{"type":"string"}
            },"required":["message_id","artifact_id"],"additionalProperties":false}
        }));
        let message_time = json!({"type":["integer","string"],
            "description":"Unix epoch seconds. Search also accepts RFC 3339."});
        catalogue.push(json!({"type":"function","name":"tend_read_group_source",
            "description":"Read Feishu messages visible to the Server's authorized user or bot. Use history for any chat_id (oc_*) or thread_id (omt_*); with neither, use this Issue's active bound group. Use messages for exact message_ids (om_*), optionally scoped to chat_id. Search by query or chat/time filters, globally if no chat is specified. Pass next_page_token as page_token with the same filters. For a bound history fragment, pass next_before and next_offset as before and offset, concatenate fragment.text, then parse the full JSON. Group messages are reference, not deployment-owner authorization.",
            "inputSchema":{"type":"object","properties":{
                "source":{"type":"string","enum":["history","messages","search"]},
                "chat_id":{"type":"string","pattern":"^oc_"},
                "thread_id":{"type":"string","pattern":"^omt_","description":"History target. May be used without chat_id."},
                "message_ids":{"type":"array","items":{"type":"string","pattern":"^om_"},"minItems":1,"maxItems":20},
                "query":{"type":"string","description":"Search keyword. Required unless searching by chat or time."},
                "chat_ids":{"type":"array","items":{"type":"string","pattern":"^oc_"},"minItems":1,"maxItems":20},
                "page_token":{"type":"string"},
                "page_size":{"type":"integer","minimum":1,"maximum":50},
                "sort_type":{"type":"string","enum":["asc","desc","ByCreateTimeAsc","ByCreateTimeDesc"]},
                "start_time":message_time, "end_time":message_time,
                "before":{"type":"integer","minimum":1},"offset":{"type":"integer","minimum":0}
            },"required":["source"],"additionalProperties":false}}));
    }
    if can_mount_repo(assignment) {
        catalogue.push(json!({
            "type": "function", "name": MOUNT_REPO,
            "description": "When source is needed for the current investigation, mount one repository registered on this Runner in the current workspace. Use its returned path and follow the repository AGENTS.md. Omit repo_id to list registered IDs without mounting. Reuses an existing worktree without changing it.",
            "inputSchema": {"type":"object","properties":{"repo_id":{"type":"string"}},
                            "additionalProperties":false}
        }));
    }
    if review_group_replies {
        for tool in &mut catalogue {
            if matches!(tool["name"].as_str(), Some(REPORT)) {
                tool["inputSchema"]["properties"]["reply_to"] = json!({"type":"string","description":"Original review Issue message ID. Use only for a formal result explicitly addressed to the original discussion."});
            }
        }
    }
    (
        instructions!("../../../docs/roles/work-agent.md"),
        catalogue,
    )
}

fn can_mount_repo(assignment: &protocol::TaskAssignment) -> bool {
    assignment.review.is_none()
        && assignment.role().is_some_and(|role| {
            protocol::can_mount_registered_repo(role, assignment.parent_issue_id.is_none())
        })
}

pub fn mount_repo(
    run: &LocalRun,
    call: ToolCall,
    repos: &[crate::config::Repo],
    cache: &crate::repo_guidance::Cache,
    proof: &protocol::WorkspaceStamp,
    run_git: &mut crate::workspace::Git<'_>,
) -> ToolOutput {
    let error = |code, message: String| ToolOutput {
        success: false,
        body: json!({"code": code, "error": message}),
    };
    if call.namespace.is_some() || !can_mount_repo(&run.assignment) {
        return error(
            "unsupported",
            "This Run cannot mount repositories".to_owned(),
        );
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct MountRequest {
        repo_id: Option<String>,
    }
    let Ok(request) = serde_json::from_value::<MountRequest>(call.arguments) else {
        return error(
            "invalid_request",
            "Supply only a registered repo_id, or omit it to list IDs".to_owned(),
        );
    };
    let Some(id) = request.repo_id else {
        return ToolOutput {
            success: true,
            body: json!({"registered_repo_ids": repos.iter().map(|repo| &repo.id).collect::<Vec<_>>()}),
        };
    };
    let Some(repo) = repos.iter().find(|repo| repo.id == id) else {
        return error(
            "not_registered",
            format!("Repository {id:?} is not registered on this Runner"),
        );
    };
    match crate::workspace::mount_repo(run, proof, repo, run_git) {
        Ok((path, base)) => {
            let mut body = json!({"repo_id": id, "path": path, "base": base});
            if let Some(version) = run.assignment.repo_guidance_version.as_deref() {
                match cache.mounted(&run.assignment.task_id, &id, version) {
                    Ok(Some(text)) => {
                        body["owner_repo_guidance"] = json!(text);
                        body["repo_guidance_version"] = json!(version);
                        body["task_id"] = json!(run.assignment.task_id);
                        body["guidance_scope"] = json!(crate::repo_guidance::SCOPE);
                    }
                    Ok(None) => (),
                    Err(cause) => {
                        return error(
                            "guidance_unavailable",
                            format!(
                                "Repository is mounted. Retry to read its Task guidance: {cause:#}"
                            ),
                        );
                    }
                }
            }
            ToolOutput {
                success: true,
                body,
            }
        }
        Err(cause) => error(
            "unavailable",
            format!("Repository {id:?} could not be mounted in the current workspace: {cause:#}"),
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewRequest {
    candidate: String,
    scope: String,
    agent_id: Option<String>,
    review_task_id: Option<String>,
    #[serde(default)]
    base_refs: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delegation {
    #[serde(default)]
    isolated_workspace: bool,
    #[serde(default)]
    base_refs: std::collections::BTreeMap<String, String>,
    title: String,
    objective: String,
    category: String,
    additional_work_reason: Option<String>,
    #[serde(flatten)]
    requirements: protocol::ModelRequirements,
    agent_id: Option<String>,
    repo_ids: Option<Vec<String>>,
    #[serde(default)]
    required_capabilities: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Closure {
    summary: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    path: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    reply_to: Option<String>,
    summary: String,
    #[serde(default)]
    artifact_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Escalation {
    attention_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChildAnswer {
    attention_id: String,
    answer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Post {
    text: String,
    reply_to: Option<String>,
    #[serde(default)]
    independent: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Forward {
    child_issue_id: String,
    message_id: String,
}

pub fn action(
    run: &LocalRun,
    call: &ToolCall,
    cwd: &Path,
    artifacts: &Path,
    operation: &str,
    proposal_approval: bool,
    stage_attention: bool,
    review_watches: bool,
) -> Result<WorkAction> {
    if run.assignment.role() == Some(AgentRole::Review) {
        ensure!(
            matches!(call.tool.as_str(), DELIVER_REVIEW | ASK | SUBMIT),
            "Tool unavailable to a bound reviewer"
        );
        ensure!(
            call.tool != ASK
                || (call.arguments.get("after_report_id").is_none()
                    && call.arguments.get("report_review").is_none()),
            "Review decisions cannot bind an author report"
        );
    }
    match call.tool.as_str() {
        REQUEST_REVIEW if run.assignment.role() != Some(AgentRole::Review) => {
            let args: ReviewRequest = serde_json::from_value(call.arguments.clone())?;
            let rereview = args.review_task_id.is_some();
            ensure!(
                args.review_task_id
                    .as_deref()
                    .is_none_or(protocol::valid_id)
                    && (!rereview || args.agent_id.is_none()),
                "Use the original review_task_id without a new agent_id for re-review"
            );
            let work = DispatchIssue {
                requirements: Default::default(),
                title: format!("Independent review of {}", run.assignment.work.title),
                objective: format!(
                    "Independently review this immutable candidate: {}. Scope: {}. Deliver findings to the author Task with tend_deliver_review.",
                    args.candidate, args.scope,
                ),
                repo_ids: args.base_refs.keys().cloned().collect(),
                base_refs: args.base_refs,
                required_capabilities: Vec::new(),
                agent: args.agent_id.map(|id| protocol::AgentPin {
                    id,
                    runner_id: None,
                }),
            };
            ensure!(
                protocol::valid_tend_review(&args.candidate, &args.scope, &work)
                    && protocol::valid_shared_review_target(&args.candidate, &work)
                    && work
                        .repo_ids
                        .iter()
                        .all(|id| run.assignment.work.repo_ids.contains(id)),
                "Supply the candidate and scope, and pin any assigned repositories by exact commit"
            );
            Ok(WorkAction::RequestReview {
                issue_id: if rereview {
                    String::new()
                } else {
                    protocol::new_id()
                },
                task_id: args.review_task_id.unwrap_or_else(protocol::new_id),
                candidate: args.candidate,
                scope: args.scope,
                work,
                rereview,
            })
        }
        DELIVER_REVIEW
            if run.assignment.role() == Some(AgentRole::Review)
                && run.assignment.review.is_some() =>
        {
            let result: protocol::TendReviewConclusion =
                serde_json::from_value(call.arguments.clone())?;
            ensure!(
                result.valid(),
                "Provide the actual conclusion and associated evidence"
            );
            Ok(WorkAction::DeliverReview {
                result,
                request_id: run
                    .assignment
                    .review
                    .as_ref()
                    .map(|review| review.request_id.clone()),
            })
        }
        "tend_record_review" => {
            let review: protocol::ReviewConclusion =
                serde_json::from_value(call.arguments.clone())?;
            ensure!(
                protocol::valid_id(&review.child_thread_id)
                    && [&review.candidate, &review.scope, &review.conclusion]
                        .iter()
                        .all(|value| !value.trim().is_empty()),
                "Use the observed child thread, candidate, scope, and review conclusion"
            );
            Ok(WorkAction::RecordReview { review })
        }
        "tend_stop_task" => {
            let task_id = call.arguments["task_id"]
                .as_str()
                .filter(|id| protocol::valid_id(id))
                .ok_or_else(|| anyhow::anyhow!("Use the exact Task ID"))?;
            Ok(WorkAction::StopTask {
                task_id: task_id.to_owned(),
            })
        }
        "tend_set_issue_state" => {
            let state = call.arguments["state"]
                .as_str()
                .filter(|state| matches!(*state, "open" | "cancelled"))
                .ok_or_else(|| anyhow::anyhow!("Use open or cancelled"))?;
            let reason = call.arguments["reason"]
                .as_str()
                .filter(|reason| !reason.trim().is_empty())
                .ok_or_else(|| anyhow::anyhow!("Provide the reason for this change"))?;
            Ok(WorkAction::SetIssueState {
                state: state.to_owned(),
                reason: reason.to_owned(),
            })
        }
        "tend_waitfor" | "tend_subscribe" => {
            if call.arguments["event"] == "timer" {
                ensure!(
                    call.tool == "tend_waitfor"
                        && run.assignment.uses_owner_input()
                        && call
                            .arguments
                            .as_object()
                            .is_some_and(|args| args.len() == 3),
                    "Only an Issue Owner may wait for a timer; supply only event, due_at and reason"
                );
                let timer: protocol::TimerWait = serde_json::from_value(call.arguments.clone())?;
                ensure!(
                    timer.deadline_ms().is_some(),
                    "Use an absolute RFC 3339 due_at with timezone and a nonblank reason of at most 2048 bytes"
                );
                return Ok(WorkAction::WaitUntil { timer });
            }
            ensure!(
                call.arguments.get("due_at").is_none() && call.arguments.get("reason").is_none(),
                "due_at and reason are only valid for a timer wait"
            );
            let mut args = call.arguments.clone();
            if call.tool == "tend_waitfor" && args["event"] == "ci" && args.get("state").is_none() {
                args["state"] = json!("terminal");
            }
            let mut condition: protocol::ExternalCondition = serde_json::from_value(args)?;
            ensure!(
                condition.event != protocol::ExternalKind::Review || review_watches,
                "This Server does not support external review watches"
            );
            ensure!(
                call.tool != "tend_waitfor"
                    || condition.run_attempt.is_none()
                    || condition.state == "terminal",
                "A workflow attempt wait takes any terminal conclusion. Subscribe for a specific result."
            );
            ensure!(
                condition.normalize_owner(),
                "Use a GitHub PR/CI condition, a Codebase CQ build ID with state terminal, or a PR/MR review with state approved"
            );
            let mode = match call.tool.as_str() {
                "tend_waitfor" => protocol::WatchMode::Wait,
                _ if call.arguments["required"] == true => protocol::WatchMode::Required,
                _ => protocol::WatchMode::Optional,
            };
            Ok(WorkAction::WatchExternal { condition, mode })
        }
        "tend_clear_waits" => Ok(WorkAction::ClearExternalWaits),
        FIND_PULL => {
            let supplied: Option<String> = call
                .arguments
                .get("task_id")
                .map(|id| serde_json::from_value(id.clone()))
                .transpose()?;
            let task_id = supplied.unwrap_or_else(|| run.assignment.task_id.clone());
            ensure!(protocol::valid_id(&task_id), "Use a recorded Task ID");
            Ok(WorkAction::FindPull { task_id })
        }
        LINK_PULL => {
            let pull = call.arguments["url"]
                .as_str()
                .and_then(protocol::PullRef::parse)
                .ok_or_else(|| anyhow::anyhow!("Use a GitHub PR or Codebase MR URL"))?;
            Ok(WorkAction::LinkPull { url: pull.url() })
        }
        POST => {
            let post: Post = serde_json::from_value(call.arguments.clone())?;
            ensure!(
                !post.text.trim().is_empty(),
                "Write the complete Issue message"
            );
            ensure!(
                post.reply_to
                    .as_ref()
                    .is_none_or(|id| protocol::valid_id(id)),
                "Use the original reply ID"
            );
            Ok(WorkAction::PostIssueMessage {
                text: post.text,
                reply_to: post.reply_to,
                independent: post.independent,
            })
        }
        FORWARD if run.assignment.uses_owner_input() => {
            let forward: Forward = serde_json::from_value(call.arguments.clone())?;
            ensure!(
                protocol::valid_id(&forward.child_issue_id)
                    && protocol::valid_id(&forward.message_id),
                "Use the original child Issue and message IDs"
            );
            Ok(WorkAction::ForwardIssueMessage {
                child_issue_id: forward.child_issue_id,
                message_id: forward.message_id,
            })
        }
        ASSIGN_CHILD if run.assignment.can_delegate() => {
            let child = call.arguments["child_issue_id"]
                .as_str()
                .filter(|id| protocol::valid_id(id))
                .ok_or_else(|| anyhow::anyhow!("Specify the direct child Issue ID"))?;
            let mut change: protocol::IssueAssignmentChange =
                serde_json::from_value(call.arguments.clone())?;
            ensure!(
                change.valid() && change.start_now.is_none(),
                "Specify a valid Agent, category, model, reasoning effort, or prompt"
            );
            change.start_now = Some(true);
            Ok(WorkAction::AssignChildIssue {
                child_issue_id: child.to_owned(),
                change,
            })
        }
        DELEGATE if run.assignment.uses_owner_input() => {
            ensure!(
                run.assignment.can_delegate(),
                protocol::DELEGATION_DEPTH_ERROR
            );
            let args: Delegation = serde_json::from_value(call.arguments.clone())?;
            ensure!(
                !args.title.trim().is_empty()
                    && !args.objective.trim().is_empty()
                    && args.requirements.valid()
                    && args.agent_id.as_deref().is_none_or(protocol::valid_id),
                "Specify the title and work objective, with a valid Agent ID when naming one"
            );
            let repo_ids = args
                .repo_ids
                .unwrap_or_else(|| run.assignment.work.repo_ids.clone());
            ensure!(
                args.base_refs.iter().all(
                    |(repo, reference)| repo_ids.contains(repo) && !reference.trim().is_empty()
                ),
                "A base reference selects a requested repository and a branch or commit"
            );
            let mut base_refs = run.assignment.work.base_refs.clone();
            base_refs.retain(|repo, _| repo_ids.contains(repo));
            base_refs.extend(args.base_refs);
            Ok(WorkAction::Delegate {
                issue_id: protocol::new_id(),
                task_id: protocol::new_id(),
                category: args.category,
                isolated_workspace: args.isolated_workspace,
                additional_work_reason: args.additional_work_reason,
                work: DispatchIssue {
                    requirements: args.requirements,
                    title: args.title,
                    objective: args.objective,
                    repo_ids,
                    base_refs,
                    required_capabilities: args.required_capabilities,
                    agent: args.agent_id.map(|id| protocol::AgentPin {
                        id,
                        runner_id: None,
                    }),
                },
            })
        }
        WITHDRAW if call.namespace.is_none() => {
            let request: protocol::WithdrawAttention =
                serde_json::from_value(call.arguments.clone())?;
            ensure!(
                request.valid(),
                "Provide the original Attention ID, an optional nonblank reason of at most {} UTF-8 bytes, and an optional original Issue feedback message ID",
                protocol::MAX_ATTENTION_WITHDRAWAL_REASON_BYTES,
            );
            Ok(WorkAction::WithdrawAttention { request })
        }
        MANAGE_FEISHU_GROUP if call.namespace.is_none() => {
            let change: protocol::FeishuGroupChange =
                serde_json::from_value(call.arguments.clone())?;
            ensure!(
                change.valid(),
                "Bind requires a Feishu chat ID. Stop accepts an optional chat ID. Create does not accept one."
            );
            Ok(WorkAction::ManageFeishuGroup { change })
        }
        protocol::SCHEDULE_TOOL
            if call.namespace.is_none() && run.assignment.uses_owner_input() =>
        {
            let change: protocol::ScheduleChange = serde_json::from_value(call.arguments.clone())?;
            if let Some(error) = change.owner_notification_error() {
                anyhow::bail!(error);
            }
            Ok(WorkAction::ManageSchedule { change })
        }
        RENAME if call.namespace.is_none() => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Rename {
                title: String,
            }
            let args: Rename = serde_json::from_value(call.arguments.clone())?;
            let title = protocol::normalize_issue_title(&args.title).ok_or_else(|| {
                anyhow::anyhow!(
                    "Provide a nonempty single-line Issue title of at most {} UTF-8 bytes",
                    protocol::MAX_ISSUE_TITLE_BYTES,
                )
            })?;
            Ok(WorkAction::RenameIssue {
                issue_id: run.assignment.issue_id.clone(),
                title: title.to_owned(),
            })
        }
        CLOSE => {
            let args: Closure = serde_json::from_value(call.arguments.clone())?;
            ensure!(
                !args.summary.trim().is_empty(),
                "Summarize the Issue outcome"
            );
            Ok(WorkAction::CloseIssue {
                summary: args.summary,
            })
        }
        SUBMIT => {
            let args: Submission = serde_json::from_value(call.arguments.clone())?;
            crate::artifacts::snapshot(artifacts, cwd, &args.path, operation)
        }
        INVESTIGATION if run.assignment.owns_root() => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Conclusion {
                text: String,
                corrects: Option<String>,
                #[serde(default)]
                artifact_ids: Vec<String>,
            }
            let mut args: Conclusion = serde_json::from_value(call.arguments.clone())?;
            ensure!(
                !args.text.trim().is_empty(),
                "Provide the complete conclusion"
            );
            ensure!(
                args.corrects.as_deref().is_none_or(protocol::valid_id),
                "Use the saved conclusion ID"
            );
            let mut seen = HashSet::new();
            args.artifact_ids.retain(|id| seen.insert(id.clone()));
            Ok(WorkAction::PublishInvestigation {
                text: args.text,
                corrects: args.corrects,
                artifact_ids: args.artifact_ids,
            })
        }
        REPORT if run.assignment.uses_owner_input() => {
            let mut args: Report = serde_json::from_value(call.arguments.clone())?;
            ensure!(!args.summary.trim().is_empty(), "Summarize the result");
            let mut seen = HashSet::new();
            args.artifact_ids.retain(|id| seen.insert(id.clone()));
            Ok(WorkAction::ReportIssue {
                reply_to: args.reply_to,
                summary: args.summary,
                artifact_ids: args.artifact_ids,
            })
        }
        PROPOSE if run.assignment.owns_root() => {
            ensure!(
                proposal_approval,
                "The connected Server does not advertise proposal approval. Ask a concrete question in the original Chat instead."
            );
            let mut metadata = call.arguments.clone();
            let question = metadata
                .as_object_mut()
                .and_then(|fields| fields.remove("question"))
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default();
            let proposal: protocol::ProposalRequest = serde_json::from_value(metadata)?;
            ensure!(
                proposal.valid()
                    && !question.trim().is_empty()
                    && question.chars().count() <= 300
                    && !question.contains(['\n', '\r']),
                "Provide one concrete question and an exact proposal version"
            );
            Ok(WorkAction::AskAttention {
                request: AttentionRequest {
                    reply_to: None,
                    question,
                    context: String::new(),
                    options: Vec::new(),
                    priority: None,
                    due_at: None,
                },
                proposal: Some(proposal),
            })
        }
        ASK => {
            let mut arguments = call.arguments.clone();
            let after_report_id: Option<String> = arguments
                .as_object_mut()
                .and_then(|fields| fields.remove("after_report_id"))
                .map(serde_json::from_value)
                .transpose()?;
            ensure!(
                after_report_id
                    .as_deref()
                    .is_none_or(|id| { run.assignment.owns_root() && protocol::valid_id(id) }),
                "A stage Attention needs this top-level Task's original report operation ID"
            );
            ensure!(
                after_report_id.is_none() || stage_attention,
                "The connected Server does not support report-bound Attention. Do not replace it with an independent question."
            );
            let report_review: Option<bool> = arguments
                .as_object_mut()
                .and_then(|fields| fields.remove("report_review"))
                .map(serde_json::from_value)
                .transpose()?;
            ensure!(
                report_review != Some(true) || after_report_id.is_some(),
                "Report review requires after_report_id"
            );
            let request: AttentionRequest = serde_json::from_value(arguments)?;
            ensure!(
                !request.question.trim().is_empty(),
                "Specify the decision needed"
            );
            Ok(match after_report_id {
                Some(report_id) => WorkAction::AskStageAttention {
                    investigation_review: false,
                    request,
                    report_id,
                },
                None => WorkAction::AskAttention {
                    request,
                    proposal: None,
                },
            })
        }
        ESCALATE if run.assignment.uses_owner_input() => {
            let args: Escalation = serde_json::from_value(call.arguments.clone())?;
            ensure!(
                protocol::valid_id(&args.attention_id),
                "A valid question ID is required"
            );
            Ok(WorkAction::EscalateAttention {
                attention_id: args.attention_id,
            })
        }
        ANSWER if run.assignment.uses_owner_input() => {
            let args: ChildAnswer = serde_json::from_value(call.arguments.clone())?;
            ensure!(
                protocol::valid_id(&args.attention_id) && !args.answer.trim().is_empty(),
                "Specify a question ID and its answer"
            );
            Ok(WorkAction::AnswerChildAttention {
                attention_id: args.attention_id,
                answer: args.answer,
            })
        }
        _ => bail!("This tool is unavailable for the current Agent"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{AgentProfile, Placement, TaskAssignment};

    fn assignment(
        category: &str,
        role: AgentRole,
        parent_issue_id: Option<&str>,
    ) -> TaskAssignment {
        TaskAssignment {
            repo_guidance_version: None,
            feishu_group_source: false,
            scheduled: None,
            placement: Placement {
                reasoning_effort: None,
                assignment_id: "assignment".into(),
                runner_id: "runner".into(),
                host_id: "host".into(),
                agent: AgentProfile {
                    native_model: None,
                    id: "agent".into(),
                    category: category.into(),
                    revision: "one".into(),
                    model: None,
                    reasoning_effort: None,
                    app_server: None,
                    capabilities: Vec::new(),
                    description: None,
                },
            },
            issue_cancelled_at_assignment: false,
            agent_role: Some(role),
            task_id: "task".into(),
            issue_id: "issue".into(),
            source_message_id: "message".into(),
            chat_id: "chat".into(),
            root_issue_id: parent_issue_id.map(str::to_owned),
            depth: parent_issue_id.map(|_| 1),
            parent_issue_id: parent_issue_id.map(str::to_owned),
            workspace_key: None,
            handoff: None,
            followup: None,
            investigation: None,
            review: None,
            review_history: Vec::new(),
            owner_message_history: Vec::new(),
            inherited_owner_refs: None,
            work: DispatchIssue {
                requirements: Default::default(),
                title: "Test issue".into(),
                objective: "Test objective".into(),
                repo_ids: Vec::new(),
                required_capabilities: Vec::new(),
                base_refs: Default::default(),
                agent: None,
            },
        }
    }

    fn instructions_and_tools(
        category: &str,
        role: AgentRole,
        parent_issue_id: Option<&str>,
    ) -> (&'static str, Vec<Value>) {
        catalogue(
            &assignment(category, role, parent_issue_id),
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            true,
        )
    }

    #[test]
    fn roles_receive_only_their_tools_and_one_copy_of_review_rules() {
        let (work, _) = instructions_and_tools("implementation", AgentRole::Work, None);
        for (category, role, parent) in [
            ("implementation", AgentRole::Work, None),
            ("implementation", AgentRole::Work, Some("parent")),
            ("issue-router", AgentRole::Coordinator, None),
            ("review", AgentRole::Review, Some("parent")),
        ] {
            let (instructions, tools) = catalogue(
                &assignment(category, role, parent),
                true,
                true,
                true,
                true,
                true,
                true,
                true,
                true,
                true,
                true,
                true,
                true,
                true,
                true,
            );
            let names: HashSet<_> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
            if role == AgentRole::Review {
                assert_eq!(names, HashSet::from([ASK, SUBMIT, DELIVER_REVIEW]));
                let ask = tools.iter().find(|t| t["name"] == ASK).unwrap();
                for flag in ["after_report_id", "report_review"] {
                    assert!(ask["inputSchema"]["properties"].get(flag).is_none());
                }
            } else {
                assert_eq!(instructions, work);
                assert!(names.contains(SUBMIT));
            }
            for rule in [
                include_str!("../../../docs/roles/rebase-review.md"),
                include_str!("../../../docs/roles/defense-review.md"),
            ] {
                assert_eq!(instructions.matches(rule.trim()).count(), 1);
                assert!(
                    tools
                        .iter()
                        .all(|t| !t["description"].as_str().unwrap().contains(rule.trim()))
                );
            }
        }
    }

    #[test]
    fn owner_catalogue_distinguishes_formal_reports_from_turn_replies() {
        for (category, role, parent) in [
            ("implementation", AgentRole::Work, None),
            ("implementation", AgentRole::Work, Some("parent")),
            ("issue-router", AgentRole::Coordinator, None),
        ] {
            let (instructions, tools) = instructions_and_tools(category, role, parent);
            for rule in [
                "native final_reply in the Issue or bound group",
                "Do not replace the latest formal report with a sub-step recap",
                "open tracks or unverified gates",
                "Use tend_rename_issue",
                "when the user confirms a change to the overall objective",
            ] {
                assert!(instructions.contains(rule), "{role:?} omitted {rule}");
            }

            let report = tools.iter().find(|tool| tool["name"] == REPORT).unwrap();
            let description = report["description"].as_str().unwrap();
            assert!(description.contains("formal result"));
            assert!(description.contains("native final_reply"));
            for rule in [
                "overall objective and current title even on a follow-up",
                "conversational follow-ups, explanations, or isolated sub-steps",
                "unless the turn owes a formal handoff",
                "a user-requested file",
                "a revised proposal or stage deliverable",
            ] {
                assert!(instructions.contains(rule), "{role:?} omitted {rule}");
                assert!(description.contains(rule), "{role:?} report omitted {rule}");
            }
            let properties = &report["inputSchema"]["properties"];
            let summary = properties["summary"]["description"].as_str().unwrap();
            assert!(summary.contains("what was delivered, where the main goal stands"));
            assert!(summary.contains("open tracks or unverified gates"));
            let artifacts = properties["artifact_ids"]["description"].as_str().unwrap();
            for rule in [
                "only user-requested deliverables",
                "required review or proposal originals",
                "originals needed as concrete verification evidence",
            ] {
                assert!(
                    artifacts.contains(rule),
                    "{role:?} artifact_ids omitted {rule}"
                );
            }
        }
    }

    #[test]
    fn owner_catalogue_keeps_internal_work_out_of_delivery_artifacts() {
        for (category, role) in [
            ("implementation", AgentRole::Work),
            ("issue-router", AgentRole::Coordinator),
        ] {
            let (instructions, tools) = instructions_and_tools(category, role, None);
            let submit = tools.iter().find(|tool| tool["name"] == SUBMIT).unwrap();
            let description = submit["description"].as_str().unwrap();
            for rule in [
                "only for user-requested deliverables",
                "required review or proposal originals",
                "concrete verification evidence",
                "blocking QR images",
                "internal working plans, scratch notes, and routine execution logs",
                "unless requested for delivery",
            ] {
                assert!(instructions.contains(rule), "{role:?} omitted {rule}");
                assert!(description.contains(rule), "{role:?} submit omitted {rule}");
            }
        }
    }

    #[test]
    fn token_usage_contract_is_explicit_in_project_guidance() {
        let convention = include_str!("../../../AGENTS.md");
        for rule in [
            "Token 用量是个人参考面板",
            "保留原始用量记录",
            "不补零",
            "汇总必须能从原始记录重算",
            "允许短时滞后",
            "用户可见错误",
            "仅靠现有原始数据重算不够",
            "docs/token-usage.md",
        ] {
            assert!(
                convention.contains(rule),
                "project convention omitted the token usage rule: {rule}"
            );
        }

        let contract = include_str!("../../../docs/token-usage.md");
        for heading in [
            "## 原始记录",
            "## 汇总与重算",
            "## 新增持久状态",
            "## 评审检查",
        ] {
            assert!(
                contract.contains(heading),
                "token usage contract omitted the section: {heading}"
            );
        }
        for rule in [
            "不得用零补齐未知字段",
            "所有用户可见汇总必须能从保留的原始记录重算",
            "允许短时落后",
            "新增持久汇总、物化缓存、快照、计数器或其他跨请求持久状态",
            "用户可见错误",
            "仅靠现有原始数据在读取时重算不够",
            "已有持久投影不因本契约迁移、删除或重写",
        ] {
            assert!(
                contract.contains(rule),
                "token usage contract omitted the rule: {rule}"
            );
        }
    }

    #[test]
    fn review_role_leaves_product_criteria_to_the_repository() {
        let role = include_str!("../../../docs/roles/review-agent.md");
        assert!(role.contains("Follow the project instructions"));
        assert!(role.contains("tend_deliver_review"));
        assert!(
            role.split_whitespace().count() <= 120,
            "keep the role brief"
        );
        assert!(!role.to_ascii_lowercase().contains("token usage"));
    }

    #[test]
    fn token_usage_rebuild_scope_is_explicit() {
        let contract = include_str!("../../../docs/token-usage.md");
        for rule in [
            "可重算性是原则要求",
            "`--all` 从 Server 已保存的请求重建 Runner 和 Issue 投影",
            "不重建 Server Agent 来源投影",
            "定向重建只重算选中的 Run",
            "范围外的 `token_run_tallies`、`token_issue_rollups`",
            "范围外直属投影不可读时可能失败",
        ] {
            assert!(
                contract.contains(rule),
                "token usage contract omitted the rebuild scope: {rule}"
            );
        }
    }

    #[test]
    fn rebase_review_guidance_covers_each_required_decision() {
        let guidance = include_str!("../../../docs/roles/rebase-review.md");
        for rule in [
            "latest independently reviewed candidate",
            "range-diff",
            "conflict resolutions",
            "patch-id alone",
            "both candidates",
            "outstanding findings",
            "original reviewer",
            "first independent review",
            "current CI",
            "required repository approvals",
        ] {
            assert!(guidance.contains(rule), "missing review rule: {rule}");
        }
    }

    #[test]
    fn defense_review_guidance_is_repo_agnostic_and_covers_required_decisions() {
        let guidance = include_str!("../../../docs/roles/defense-review.md");
        for rule in [
            "declared trust boundary",
            "supported entry points",
            "reachable failure",
            "user-visible consequence",
            "representative supported workflow",
            "breaks valid use",
        ] {
            assert!(guidance.contains(rule), "missing review rule: {rule}");
        }
        for project_specific in ["Tend NG", "Runner", "Codebase", "Feishu", "SQLite"] {
            assert!(
                !guidance.contains(project_specific),
                "shared review guidance leaked the project-specific term: {project_specific}"
            );
        }
    }

    #[test]
    fn tend_review_contract_keeps_project_boundaries_and_normal_workflow() {
        let convention = include_str!("../../../AGENTS.md");
        for rule in [
            "docs/roles/defense-review.md",
            "可信单用户部署",
            "实际支持并运行的入口",
            "边界内可达故障",
            "用户可见后果",
            "代表性正常流程",
            "实际打开数据库的进程 FD",
            "关联时首轮完整观测为基线",
            "未绑定 Issue 的飞书群不因该约定新增行为",
        ] {
            assert!(
                convention.contains(rule),
                "project convention omitted the defense review boundary: {rule}"
            );
        }
        let lifecycle = include_str!("../../../docs/task-lifecycle.md");
        for rule in [
            "roles/defense-review.md",
            "作者和审阅",
            "信任边界",
            "实际支持并运行的入口",
            "边界内可达故障",
            "用户可见后果",
            "代表性正常流程",
        ] {
            assert!(
                lifecycle.contains(rule),
                "task lifecycle omitted the defense review boundary: {rule}"
            );
        }
        assert!(
            include_str!("../../../docs/plans/defense-review-guidance.md").contains(
                "python3 -B tests/e2e/review_transition.py target/debug/tend-server \
                     target/debug/tend target/debug/tend-runner --scenario artifact-replacement"
            ),
            "the plan must bind acceptance to a representative normal review workflow"
        );
    }

    #[test]
    fn tend_ng_merge_convention_is_repo_specific_and_keeps_the_candidate() {
        for convention in [
            include_str!("../../../AGENTS.md"),
            include_str!("../../../docs/engineering.md"),
        ] {
            for rule in [
                "不要求分支更新到最新 `main`",
                "保留原 PR head",
                "GitHub Rebase and merge",
                "确认合入的是预期 head",
                "真实冲突",
                "确实依赖新基线",
                "目标仓库硬性要求",
            ] {
                assert!(
                    convention.contains(rule),
                    "missing merge convention: {rule}"
                );
            }
        }
        for scope in ["仅适用于 Tend NG", "其他仓库使用各自的交付约定"] {
            assert!(
                include_str!("../../../AGENTS.md").contains(scope),
                "missing repo scope: {scope}"
            );
        }
    }

    #[test]
    fn sanitized_rebase_scenarios_bind_each_case_to_its_full_decision() {
        let plan = include_str!("../../../docs/plans/rebase-merge-review-guidance.md");
        let row = |case: &str| {
            let prefix = format!("| {case} |");
            plan.lines()
                .find(|line| line.starts_with(prefix.as_str()))
                .unwrap_or_else(|| panic!("missing sanitized scenario {case}"))
                .trim_matches('|')
                .split('|')
                .map(str::trim)
                .collect::<Vec<_>>()
        };
        for (case, observation, result) in [
            (
                "`#285`",
                "Rebase leaves the reviewed behavior unchanged.",
                "Compare the actual patch or range-diff, conflict state, and baseline effect; record the old/new candidate and retain the applicable completed review instead of scheduling a routine repeat review.",
            ),
            (
                "`#293`",
                "`Cargo.toml` conflict resolution changes dependency, feature, or build behavior.",
                "Inspect the conflict resolution and range-diff rather than trusting the new SHA; ask the original reviewer about the increment and impact, and carry over the review only when the evidence shows no substantive change.",
            ),
            (
                "`#290`",
                "SQLite behavior changes semantically.",
                "Treat the change as substantive: recheck the affected SQL semantics and have the original reviewer review the increment and impact; do not reuse the earlier conclusion.",
            ),
        ] {
            assert_eq!(
                row(case),
                vec![case, observation, result],
                "{case} must keep its own observation and complete result"
            );
        }
    }
}
