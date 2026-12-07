use super::{Store, ToolCall, ToolOutput, session, tool_error};
use anyhow::Result;
use protocol::{FeishuGroupChange, IssueTransition, RenameIssue};
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

pub(super) fn tools() -> Vec<Value> {
    let issue = json!({"type":"string","description":"Issue UUID or short number (#N or N)."});
    let string = json!({"type":"string"});
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "type":"function", "name":name, "description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
        })
    };
    vec![
        tool(
            "tend_assign_issue",
            "Change the Agent, category, model or effort of a settled Issue on its bound Host. Optionally start immediately with instructions. Inspect tend_agent_candidates for live options first.",
            json!({"issue_id":issue,"agent_id":string,"category":string,"model":string,"reasoning_effort":string,"prompt":string,"start_now":{"type":"boolean"}}),
            &["issue_id"],
        ),
        tool(
            "tend_set_issue_state",
            "Cancel an Issue or explicitly reopen it. Use tend_backlog_issue to park open work.",
            json!({"issue_id":issue,"state":{"type":"string","enum":["cancelled","open"]},"reason":string}),
            &["issue_id", "state", "reason"],
        ),
        tool(
            "tend_rename_issue",
            "Rename an existing Issue at the user's request.",
            json!({"issue_id":issue,"title":string}),
            &["issue_id", "title"],
        ),
        tool(
            "tend_manage_feishu_group",
            "Create, bind or stop Feishu group sync for an Issue. Supply chat_id for bind or to stop a specific group.",
            json!({"issue_id":issue,"action":{"type":"string","enum":["create","bind","stop"]},"chat_id":string}),
            &["issue_id", "action"],
        ),
        tool(
            "tend_manage_telegram_topic",
            "Create or check a dedicated Telegram topic for an existing Issue without starting work, or manage sync. Use create_dedicated for a dedicated topic only, status to read the confirmed topic_url, create to create or resume sync, and stop to stop sync.",
            json!({"issue_id":issue,"action":{"type":"string","enum":["create_dedicated","status","create","stop"]}}),
            &["issue_id", "action"],
        ),
        tool(
            "tend_reclaim_workspace",
            "Request Runner reclamation of a settled top-level Issue's workspace.",
            json!({"issue_id":issue}),
            &["issue_id"],
        ),
    ]
}

pub(super) fn operation_id(source: &str, tool: &str, issue: &str, arguments: Value) -> String {
    format!(
        "router-{}",
        session::digest(&json!([source, tool, issue, arguments]))
    )
}

pub(super) fn manage(store: &mut Store, attempt: &str, call: ToolCall) -> Result<ToolOutput> {
    let Some(source) = store.main_user_request(attempt, &call)? else {
        return Ok(tool_error(
            "Issue management requires a direct user request in Main Chat",
        ));
    };
    let mut args = call.arguments;
    let Some(fields) = args.as_object_mut() else {
        return Ok(tool_error("Expected Issue management arguments"));
    };
    let reference = fields.remove("issue_id").unwrap_or_default();
    let Some(issue) = store.resolve_issue(reference.as_str().unwrap_or_default())? else {
        return Ok(tool_error("Issue not found"));
    };
    let operation = |arguments| operation_id(&source, &call.tool, &issue, arguments);
    let (id, mut body) = match call.tool.as_str() {
        "tend_assign_issue" => {
            let change = match serde_json::from_value::<protocol::IssueAssignmentChange>(args) {
                Ok(change) if change.valid() => change,
                _ => {
                    return Ok(tool_error(
                        "Specify an Agent, category, model, reasoning effort, or prompt",
                    ));
                }
            };
            let id = operation(json!(change));
            let (_, body) = crate::issue_assignment_response(
                store.assign_issue(&issue, true, &id, &change, false),
            )?;
            (id, body)
        }
        "tend_set_issue_state" => {
            let state = args["state"].as_str().unwrap_or_default();
            let reason = args["reason"].as_str().unwrap_or_default().trim();
            if !matches!(state, "cancelled" | "open") || reason.is_empty() {
                return Ok(tool_error(
                    "Provide cancelled or open and a nonempty reason",
                ));
            }
            let id = operation(json!([state, reason]));
            let input = IssueTransition {
                operation_id: id.clone(),
                state: state.into(),
                reason: reason.into(),
            };
            let (status, body) = crate::control_response(store.transition_issue(&issue, &input)?)?;
            (id, if status == 200 { json!(input) } else { body })
        }
        "tend_rename_issue" => {
            let Some(title) = args["title"]
                .as_str()
                .and_then(protocol::normalize_issue_title)
            else {
                return Ok(tool_error("Provide a valid nonempty Issue title"));
            };
            let id = operation(json!(title));
            let input = RenameIssue {
                operation_id: id.clone(),
                title: title.into(),
            };
            (
                id,
                crate::control_response(store.rename_issue(&issue, &input)?)?.1,
            )
        }
        "tend_manage_feishu_group" => {
            let Ok(change) = serde_json::from_value::<FeishuGroupChange>(args) else {
                return Ok(tool_error("Invalid Feishu group command"));
            };
            if !change.valid() {
                return Ok(tool_error("Invalid Feishu group action or chat ID"));
            }
            let id = operation(json!(change));
            let body = store.change_group(
                &issue,
                &id,
                change.action.as_str(),
                change.chat_id.as_deref(),
            )?;
            (id, body)
        }
        "tend_manage_telegram_topic" => {
            let Some(action @ ("create_dedicated" | "status" | "create" | "stop")) =
                args["action"].as_str()
            else {
                return Ok(tool_error(
                    "Provide create_dedicated, status, create or stop for the Telegram topic",
                ));
            };
            if action == "status" {
                return Ok(match store.issue_telegram_topic(&issue)? {
                    Some(body) => ToolOutput {
                        success: true,
                        body,
                    },
                    None => tool_error("Issue not found"),
                });
            }
            let id = operation(json!(action));
            let body = if action == "create_dedicated" {
                store.create_dedicated_telegram_topic(&issue, &id)?
            } else {
                store.change_telegram_topic(&issue, &id, action)?
            };
            (id, body)
        }
        "tend_reclaim_workspace" => {
            let id = operation(Value::Null);
            let (_, body) = crate::control_response(store.reclaim_workspace(&issue, &id)?)?;
            (id, body)
        }
        _ => return Ok(tool_error("Unknown Issue management tool")),
    };
    let success = body.get("error").is_none();
    if success {
        body["operation_id"] = json!(id);
    }
    Ok(ToolOutput { success, body })
}
