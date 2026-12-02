"""Scripted Router decisions for the repository ownership integration fixture."""

import json

COMPONENT = "Fix the crash in Krypton's renderer."
INTEGRATION = "Fix the Krypton integration in the host-app repository."
RECORD = "Record the Krypton renderer crash for later without starting work."
AMBIGUOUS = "Fix the crash at the boundary between the renderer and its host."
FOLLOWUP = "Is the recorded renderer Issue running yet?"
DIRECTORY = "Which repositories are registered?"
ANSWERS = {
    COMPONENT: "Queued the renderer fix.",
    INTEGRATION: "Queued the host integration fix.",
    RECORD: "Recorded for later.",
    AMBIGUOUS: "Should the fix change the renderer or the host integration?",
    FOLLOWUP: "The recorded Issue is still in backlog.",
    DIRECTORY: None,
}


def respond(text, call):
    if text == FOLLOWUP:
        board = call("tend_list_issues", {})
        [record] = [item for item in board["issues"] if item["title"] == RECORD]
        issue = call("tend_read_issue", {"issue_id": record["id"]})
        assert "task_id" not in issue
    elif text == INTEGRATION:
        call("tend_dispatch_issue", {"objective": text, "title": text, "repo_ids": ["host-app"],
                                     "category": "implementation"})
    else:
        directory = call("tend_query_repositories", {"intent": text})
        rows = directory["repositories"]
        if text == DIRECTORY:
            return json.dumps({"repositories": rows, "warned": bool(directory.get("description_warning"))},
                              sort_keys=True)
        owners = {row["description"]: row["id"] for row in rows}
        repo = owners["Krypton renderer and XElement components."]
        if text == AMBIGUOUS:
            assert owners["Host integration with the renderer."] != repo
        else:
            tool = "tend_record_issue" if text == RECORD else "tend_dispatch_issue"
            receipt = call(tool, {"objective": text, "title": text, "repo_ids": [repo],
                                  "category": "implementation"})
            assert ("task_id" in receipt) == (text != RECORD)
    return ANSWERS[text]
