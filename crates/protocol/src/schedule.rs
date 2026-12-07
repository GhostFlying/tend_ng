use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleSummary {
    pub next_ms: Option<i64>,
    pub paused: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScheduledOccurrence {
    pub schedule_id: String,
    pub planned_ms: i64,
}

pub const SCHEDULE_TOOL: &str = "tend_manage_schedule";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleChange {
    Create {
        schedule_id: String,
        objective: String,
        timezone: String,
        rule: String,
        notify: ScheduleNotify,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        group_notify: bool,
    },
    Reschedule {
        schedule_id: String,
        timezone: String,
        rule: String,
    },
    SetNotify {
        schedule_id: String,
        notify: ScheduleNotify,
    },
    SetGroupNotify {
        schedule_id: String,
        group_notify: bool,
    },
    Pause {
        schedule_id: String,
    },
    Resume {
        schedule_id: String,
    },
    RunNow {
        schedule_id: String,
    },
    PauseAll {},
    ResumeAll {},
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleNotify {
    Each,
    Exceptions,
}

impl ScheduleChange {
    pub fn owner_notification_error(&self) -> Option<&'static str> {
        match self {
            Self::SetNotify { .. } => Some(
                "Schedule notification mode changes require the deployer's direct main Chat request",
            ),
            Self::SetGroupNotify { .. }
            | Self::Create {
                group_notify: true, ..
            } => Some(
                "Feishu schedule notifications require the deployer's direct main Chat request",
            ),
            _ => None,
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Create { schedule_id, .. }
            | Self::Reschedule { schedule_id, .. }
            | Self::SetNotify { schedule_id, .. }
            | Self::SetGroupNotify { schedule_id, .. }
            | Self::Pause { schedule_id }
            | Self::Resume { schedule_id }
            | Self::RunNow { schedule_id } => Some(schedule_id),
            Self::PauseAll {} | Self::ResumeAll {} => None,
        }
    }
}

pub fn schedule_tool(router: bool) -> Value {
    let mut schema = json!({"type":"object","properties":{
        "action":{"type":"string","enum":["create","reschedule","pause","resume","run_now","pause_all","resume_all"]},
        "schedule_id":{"type":"string","description":"Stable short ID unique within this Issue. Required except for pause_all and resume_all."},
        "objective":{"type":"string","description":"Required for create. Freeze the authorized work and its stopping point."},
        "timezone":{"type":"string","description":"Required for create and reschedule. IANA time zone."},
        "rule":{"type":"string","description":"Required for create and reschedule. Five-field cron, hourly, daily, weekdays, weekly, or a one-time RFC 3339 timestamp."},
        "notify":{"type":"string","enum":["each","exceptions"],"description":format!(
            "Required for {}. 'each' reports every occurrence. 'exceptions' keeps ordinary scheduled reports and messages in the Issue and its dedicated rooms while keeping Main Chat quiet except for failures, overlaps, cancellations and Attentions.",
            if router { "create and set_notify" } else { "create" }
        )}
    },"required":["action"],"additionalProperties":false});
    if router {
        schema["properties"]["action"]["enum"]
            .as_array_mut()
            .expect("schedule action enum")
            .extend([json!("set_notify"), json!("set_group_notify")]);
        schema["properties"]["group_notify"] = json!({"type":"boolean","description":"Opt in to terminal Run messages in the dedicated Feishu work group. Defaults to false at creation. Required for set_group_notify, which applies to future occurrences only."});
        schema["properties"]["issue_id"] =
            json!({"type":"string","description":"Existing Issue ID or displayed number."});
        schema["required"] = json!(["action", "issue_id"]);
    }
    json!({"type":"function","name":SCHEDULE_TOOL,"description":if router {
        "Manage a schedule on the specified existing Issue only on the deployer's direct instruction. Record a long-lived Issue first only when commissioned. Read the Issue to inspect definitions. Time grants no new authority."
    } else {
        "Manage a schedule on your own Issue within its fixed authorization. Each occurrence creates an independent Task. For a one-time check within this Task use tend_waitfor. The receipt confirms Runner-local acceptance. Issue activity records the Server outcome and rejection reason under that operation ID."
    }, "inputSchema":schema})
}
