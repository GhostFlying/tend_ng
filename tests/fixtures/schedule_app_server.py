"""Fixed Chat and Owner turns for the isolated Issue schedule exercise."""
import issue_title_app_server as app

TOOL = "tend_manage_schedule"
CI = "工作日 CI 简报"
SELF = "依赖更新检查"
PAUSED = "发布窗口核对"
NONE = "文档索引维护"


def create(name, rule, objective, **target):
    return app.call(TOOL, {"action": "create", "schedule_id": name, "timezone": "Asia/Shanghai",
                           "rule": rule, "objective": objective, "notify": "exceptions", **target})


def router():
    import json
    assert TOOL in app.tools
    if app.text.startswith("Tend Attention for"):
        fact = json.loads(app.text.split("\n", 1)[1])
        app.call("tend_publish_attention", {"attention_id": fact["attention_id"], "text": fact["request"]["question"]})
        return
    if app.text in (CI, SELF, PAUSED, NONE):
        start = app.text == SELF
        issue = app.call("tend_dispatch_issue" if start else "tend_record_issue", {
            "title": app.text, "objective": app.text, "category": "implementation",
        })["issue_id"]
        target = {"issue_id": issue}
        if app.text == CI:
            create("weekday-ci", "weekdays", "检查最近一次 CI，并在此 Issue 汇总结果。", **target)
            create("weekly-summary", "weekly", "汇总本周 CI 结果。", **target)
            app.call(TOOL, {**target, "action": "pause", "schedule_id": "weekly-summary"})
        if app.text == PAUSED:
            create("release-window", "daily", "核对已登记的发布窗口。", **target)
            app.call(TOOL, {**target, "action": "pause_all"})
        app.save(app.text + ".json", issue)
    elif app.text == "运行一次简报":
        issue = json.loads((app.root / (CI + ".json")).read_text())
        app.call(TOOL, {"issue_id": issue, "schedule_id": "weekday-ci", "action": "run_now"})
    elif app.text == "追加核对":
        issue = json.loads((app.root / (CI + ".json")).read_text())
        app.call(TOOL, {"issue_id": issue, "schedule_id": "verify-once", "action": "run_now"})
    elif app.text in ("运行后核对", "停放后核对"):
        from datetime import datetime, timezone, timedelta
        issue = json.loads((app.root / (CI + ".json")).read_text())
        deadline = datetime.now(timezone.utc) + timedelta(seconds=1)
        if app.text == "运行后核对":
            create("verify-once", deadline.isoformat(), "核对本期简报的记录。", issue_id=issue)
        else:
            app.call(TOOL, {"issue_id": issue, "action": "reschedule", "schedule_id": "verify-once",
                            "timezone": "Asia/Shanghai", "rule": deadline.isoformat()})
    else:
        raise AssertionError(app.text)


def owner(assignment):
    if assignment.get("scheduled"):
        assert "fixed authorized instruction" in app.text
        assert "close again when settled" not in app.text
    assert TOOL in app.tools
    if assignment["work"]["title"] == SELF:
        create("dependency-check", "0 10 * * 1-5", "检查当前 Issue 的依赖版本。")
        receipt = create("dependency-check", "daily", "重复登记")
        app.save("duplicate.json", receipt["operation_id"])
        app.call(TOOL, {"action": "pause_all", "issue_id": "other"}, success=False)
    elif not assignment.get("scheduled"):
        assert assignment["work"]["title"] == CI
        if not (app.root / "restart-question.json").exists():
            question = app.call("tend_request_attention", {"question": "继续核对本期简报吗？"})
            app.save("restart-question.json", question["operation_id"])
    elif assignment["scheduled"]["schedule_id"] == "weekday-ci":
        assert assignment["work_objective_kind"] == "scheduled_occurrence"
        assert "检查最近一次 CI" in assignment["work"]["objective"]
        app.save("ci-turn.json", assignment)
        app.wait("finish-ci")
    else:
        assert assignment["scheduled"]["schedule_id"] == "verify-once"
        assert "核对本期简报" in assignment["work"]["objective"]
        app.save("verify-turn.json", assignment)


if __name__ == "__main__":
    app.serve_router = router
    app.serve_worker = owner
    app.main()
